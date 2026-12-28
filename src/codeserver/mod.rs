//! VS Code in the browser: [code-server](https://github.com/coder/code-server)
//! workspaces, one per account.
//!
//! code-server comes from App Center as the official package
//! [`PACKAGE_ID`] (app id [`APP_ID`]): the upstream release, unmodified, and
//! a small window that frames `/code/`. Its versions follow code-server's own
//! releases (the package repository watches them), so a new code-server shows
//! in App Center as an update like any other package.
//!
//! RAST runs it, not the package: code-server needs the account's files as a
//! real folder (its terminal, git, builds), which an app package's server
//! program, under a user of its own, never sees. So each account gets its own
//! container from the Docker worker ([`crate::worker`]), made like a Terminal
//! sandbox ([`crate::sandbox`]):
//!
//! * the account's home folder at `/home/<name>` and the shared folders it
//!   may use at `/shared/<name>` (read-only unless it may write there),
//!   nothing else of RAST's storage; App Center's runtimes and the
//!   code-server package read-only;
//! * a read-only system, a memory `/tmp`, no capabilities,
//!   `no-new-privileges`, the account's uid (File Station sees the files as
//!   usual); no limit on processes for VS Code, whose terminals run builds
//!   and coding agents, and on memory and cores only what administrators
//!   chose ([`limits`], none by default); a phone has its own ([`PHONE`]);
//! * no network for accounts that are not administrators, as in a Terminal
//!   sandbox (Docker's bridge reaches the server's services and its private
//!   networks); Docker's bridge for administrators, who have a root shell on
//!   the server anyway, so extensions install from Open VSX.
//!
//! code-server listens on a Unix socket the worker shares with the web
//! server ([`Program::workspace_socket`]); RAST serves it at [`URL_PREFIX`] to the
//! signed-in account ([`proxy`]), with code-server's own sign-in off. VS Code
//! goes on while its window is open on the account's desktop, also when no
//! browser shows the desktop (signed out, the tab closed), and stops
//! [`WINDOW_CLOSED_STOP`] after the window was closed, unless an administrator
//! keeps theirs running ([`workspaces::keeps_running`]); it also stops when
//! the account loses the app.
//!
//! Accounts that are not administrators need an administrator's grant
//! (Control Panel → Groups or Users, like Terminal): VS Code runs their code.
//!
//! An Android phone ([`PHONE`], the `android-emulator` package), a MySQL
//! server ([`MYSQL`], the `mysql` package), phpMyAdmin ([`PHPMYADMIN`], the
//! `phpmyadmin` package), RAST DB Studio ([`DB_STUDIO`], the `rast-db`
//! package) and the server side of RAST Code ([`EDITOR`], the `rast-code`
//! package) run the same way; [`program`] says what differs.

pub mod limits;
pub mod program;
pub mod proxy;
pub mod webviews;
pub mod workspaces;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

pub use limits::Limits;
pub use program::{Program, ALL, CODE, DB_STUDIO, EDITOR, MYSQL, PHONE, PHPMYADMIN};
pub use workspaces::Workspaces;

/// The App Center package that brings code-server.
pub const PACKAGE_ID: &str = "code-server";
/// The desktop app of [`PACKAGE_ID`].
pub const APP_ID: &str = "vscode";
/// Where RAST serves an account's workspace (no trailing slash).
pub const URL_PREFIX: &str = "/code";
/// code-server inside the package's version folder.
pub const PROGRAM: &str = "code-server/bin/code-server";
/// Where the package's version folder is inside a workspace container.
pub const PACKAGE_MOUNT: &str = "/opt/code-server";
/// Where the workspace's socket folder is inside its container.
pub const SOCKET_MOUNT: &str = "/run/rast-code";
/// The socket's name, in [`SOCKET_MOUNT`] and in [`Program::workspace_socket`].
pub const SOCKET_NAME: &str = "code.sock";

/// Where shared folders are inside a workspace container: `/shared/<name>`,
/// the same path as in RAST.
pub const SHARED_MOUNT: &str = "/shared";
/// The folder with the workspace file that shows the home folder and the
/// shared folders side by side (read-only in the container).
pub const WORKSPACE_MOUNT: &str = "/rast";
/// The workspace file in [`WORKSPACE_MOUNT`].
pub const WORKSPACE_FILE: &str = "RAST.code-workspace";

/// Workspaces running at once on the server.
pub const MAX_RUNNING: usize = 8;
/// An Android phone without an open window for this long stops.
pub const IDLE_STOP: Duration = Duration::from_secs(30 * 60);
/// VS Code stops once its window has been closed (and no browser tab shows
/// it) for this long: a reload or a window opened again at once keeps it.
pub const WINDOW_CLOSED_STOP: Duration = Duration::from_secs(2 * 60);
/// How long code-server waits for a window that lost its connection (a
/// laptop asleep) before it lets go of it and of terminals detached from it,
/// in seconds; its own default is 3 hours. RAST decides when a workspace
/// stops, so this only has to outlast a long absence.
pub const RECONNECT_GRACE_SECS: u64 = 7 * 24 * 60 * 60;
/// How long starting a workspace may take (the container and code-server).
pub const START_TIMEOUT: Duration = Duration::from_secs(90);

/// A package version as it may name a folder: what App Center accepts.
pub fn valid_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// One request to the worker, one JSON line each way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Make sure the account's workspace runs code-server `version` of the
    /// installed package. `network`: Docker's bridge, or none. One that runs
    /// this version with this network already stays as it is.
    Start {
        owner: i64,
        name: String,
        version: String,
        network: bool,
        /// The shared folders the account may use now, with RAST's own
        /// read/write decision for each.
        #[serde(default)]
        shares: Vec<ShareMount>,
        /// Its memory and cores ([`limits`]); the program's own without.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limits: Option<Limits>,
    },
    /// Give the account's running workspace these limits:
    /// `{running, memory: now|next-start}`. Less memory than it has waits
    /// until it starts again.
    Resize { owner: i64, limits: Limits },
    /// Stop and remove the account's workspace container (its files stay).
    Stop { owner: i64 },
    /// Every workspace container: `{workspaces: [{owner, running}]}`.
    List,
    /// The image: `{image: ready|building|failed|missing, imageError}`.
    Status,
}

/// A shared folder for a workspace: shown at `/shared/<name>`, from
/// `<shared>/<container>`, writable only when `write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareMount {
    pub name: String,
    pub container: String,
    pub write: bool,
}

/// A share name as it may name a mount target: one path component Docker's
/// comma separated `--mount` list takes as it is.
pub fn valid_share_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ',', '"', '\''])
        && !name.chars().any(char::is_control)
}

/// The label value for the shared folders a container has mounted:
/// `r|w:<hex container>:<hex name>`, joined by `.`.
pub fn encode_shares(shares: &[ShareMount]) -> String {
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    shares
        .iter()
        .map(|share| {
            format!(
                "{}:{}:{}",
                if share.write { "w" } else { "r" },
                hex(&share.container),
                hex(&share.name)
            )
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// [`encode_shares`] read back; nothing for a value it did not write (a
/// container from before shared folders were mounted has no label).
pub fn decode_shares(value: &str) -> Vec<ShareMount> {
    let unhex = |text: &str| -> Option<String> {
        if !text.len().is_multiple_of(2) {
            return None;
        }
        let bytes = (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
            .collect::<Option<Vec<u8>>>()?;
        String::from_utf8(bytes).ok()
    };
    value
        .trim()
        .split('.')
        .filter_map(|entry| {
            let mut parts = entry.split(':');
            let write = match parts.next()? {
                "w" => true,
                "r" => false,
                _ => return None,
            };
            let container = unhex(parts.next()?)?;
            let name = unhex(parts.next()?)?;
            parts.next().is_none().then_some(ShareMount {
                name,
                container,
                write,
            })
        })
        .collect()
}

/// Whether a workspace with `mounted` shared folders may go on when the
/// account may use `allowed` now: none it lost, none it may only read now
/// that it could write.
pub fn still_allowed(mounted: &[ShareMount], allowed: &[ShareMount]) -> bool {
    mounted.iter().all(|share| {
        allowed
            .iter()
            .any(|now| now.container == share.container && (now.write || !share.write))
    })
}

/// What the worker answers: `{ok: true, …}` or `{ok: false, code, message}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// `off` (no worker), `preparing` (the image is being built), `starting`
    /// (its container runs and does not answer yet), `invalid`,
    /// `unavailable`, `busy`.
    pub code: String,
    pub message: String,
}

impl Refused {
    /// Nothing went wrong: ask again in a while.
    pub fn later(&self) -> bool {
        matches!(self.code.as_str(), "preparing" | "starting")
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A workspace container the worker knows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Listed {
    pub owner: i64,
    pub running: bool,
    /// The code-server version it runs (absent for containers made before
    /// versions were labelled).
    #[serde(default)]
    pub version: Option<String>,
    /// The shared folders mounted in it.
    #[serde(default)]
    pub shares: Vec<ShareMount>,
}

/// The web server's client of the worker's workspace socket.
#[derive(Debug, Clone)]
pub struct Client {
    program: &'static Program,
    socket: PathBuf,
}

impl Client {
    pub fn new(program: &'static Program, worker_socket: &Path) -> Self {
        Self {
            program,
            socket: program.control_socket(worker_socket),
        }
    }

    /// Send one request and read its answer.
    pub async fn call(&self, request: &Request) -> Result<Value, Refused> {
        let limit = match request {
            Request::Start { .. } => START_TIMEOUT,
            _ => Duration::from_secs(30),
        };
        match tokio::time::timeout(limit, self.exchange(request)).await {
            Ok(result) => result,
            Err(_) => Err(Refused {
                code: "unavailable".into(),
                message: "the Docker helper did not answer in time".into(),
            }),
        }
    }

    async fn exchange(&self, request: &Request) -> Result<Value, Refused> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|_| Refused {
                code: "off".into(),
                message: format!(
                    "{} needs Docker: turn it on in App Center (Docker), then try again",
                    self.program.name
                ),
            })?;
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(request).map_err(|e| Refused {
            code: "invalid".into(),
            message: e.to_string(),
        })?;
        line.push(b'\n');
        let lost = |e: std::io::Error| Refused {
            code: "unavailable".into(),
            message: format!("lost the Docker helper: {e}"),
        };
        write.write_all(&line).await.map_err(lost)?;
        let mut reader = BufReader::new(read).take(1024 * 1024);
        let mut answer = String::new();
        reader.read_line(&mut answer).await.map_err(lost)?;
        parse_answer(&answer)
    }

    /// The account's workspace runs (or is starting).
    pub async fn start(
        &self,
        owner: i64,
        name: &str,
        version: &str,
        network: bool,
        shares: Vec<ShareMount>,
        limits: Option<Limits>,
    ) -> Result<Value, Refused> {
        self.call(&Request::Start {
            owner,
            name: name.to_string(),
            version: version.to_string(),
            network,
            shares,
            limits,
        })
        .await
    }

    /// Give a running workspace other limits; whether all of them are in use
    /// now (nothing runs: yes, the next one starts with them).
    pub async fn resize(&self, owner: i64, limits: Limits) -> Result<bool, Refused> {
        let answer = self.call(&Request::Resize { owner, limits }).await?;
        Ok(answer.get("memory").and_then(Value::as_str) != Some("next-start"))
    }

    pub async fn stop(&self, owner: i64) -> Result<(), Refused> {
        self.call(&Request::Stop { owner }).await.map(|_| ())
    }

    pub async fn list(&self) -> Result<Vec<Listed>, Refused> {
        let value = self.call(&Request::List).await?;
        Ok(value
            .get("workspaces")
            .cloned()
            .and_then(|list| serde_json::from_value(list).ok())
            .unwrap_or_default())
    }
}

trait TakeExt: Sized {
    fn take(self, limit: u64) -> tokio::io::Take<Self>;
}

impl<R: tokio::io::AsyncRead> TakeExt for BufReader<R> {
    fn take(self, limit: u64) -> tokio::io::Take<Self> {
        tokio::io::AsyncReadExt::take(self, limit)
    }
}

/// `{ok: true, …}` → the object; `{ok: false, code, message}` → [`Refused`].
pub(crate) fn parse_answer(line: &str) -> Result<Value, Refused> {
    let value: Value = serde_json::from_str(line.trim()).map_err(|_| Refused {
        code: "unavailable".into(),
        message: "the Docker helper gave no answer; restart rast-worker.service so it runs the same version as RAST".into(),
    })?;
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(value);
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Err(Refused {
        code: match text("code") {
            code if code.is_empty() => "unavailable".into(),
            code => code,
        },
        message: match text("message") {
            message if message.is_empty() => "the Docker helper refused".into(),
            message => message,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounted_shares_are_labelled_and_read_back() {
        let shares = vec![
            ShareMount {
                name: "Team files".into(),
                container: "Team files".into(),
                write: true,
            },
            ShareMount {
                name: "Résumés".into(),
                container: "resumes-2".into(),
                write: false,
            },
        ];
        let label = encode_shares(&shares);
        assert!(!label.contains([' ', ',', '\t']));
        assert_eq!(decode_shares(&label), shares);
        assert!(decode_shares("").is_empty());
        assert!(decode_shares("<no value>").is_empty());
        assert!(decode_shares("x:00:00").is_empty());
    }

    #[test]
    fn share_names_that_cannot_be_a_mount_target_are_refused() {
        assert!(valid_share_name("Team files"));
        assert!(valid_share_name("Résumés 2026"));
        for bad in ["", ".", "..", "a/b", "a,b", "a\"b", "a\nb", "a\\b"] {
            assert!(!valid_share_name(bad), "{bad:?}");
        }
    }
    use serde_json::json;

    #[test]
    fn paths_sit_next_to_the_workers_socket() {
        let worker = Path::new("/run/rast/worker.sock");
        assert_eq!(
            CODE.control_socket(worker),
            Path::new("/run/rast/code.sock")
        );
        assert_eq!(CODE.workspace_dir(worker, 7), Path::new("/run/rast/code/7"));
        assert_eq!(
            CODE.workspace_socket(worker, 7),
            Path::new("/run/rast/code/7/sock/code.sock")
        );
    }

    #[test]
    fn versions_are_checked() {
        for good in ["4.96.4", "4.100.0-rc.1", "1.0.0+2"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "4.96/4",
            "-4",
            &"1".repeat(65),
            "4 1",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }

    #[test]
    fn requests_are_tagged_and_strict() {
        let start = Request::Start {
            owner: 7,
            name: "alice".into(),
            version: "4.96.4".into(),
            network: false,
            shares: vec![ShareMount {
                name: "Team".into(),
                container: "Team".into(),
                write: false,
            }],
            limits: Some(Limits {
                memory_mb: Some(8192),
                cpus: None,
            }),
        };
        assert_eq!(
            serde_json::to_value(&start).unwrap(),
            json!({"do": "start", "owner": 7, "name": "alice", "version": "4.96.4", "network": false,
                "shares": [{"name": "Team", "container": "Team", "write": false}],
                "limits": {"memoryMb": 8192, "cpus": null}})
        );
        // From a web server that sends no shared folders or limits: none.
        let older: Request = serde_json::from_value(
            json!({"do": "start", "owner": 7, "name": "alice", "version": "4.96.4", "network": false}),
        )
        .unwrap();
        assert!(matches!(older, Request::Start { shares, limits: None, .. } if shares.is_empty()));
        assert_eq!(
            serde_json::from_value::<Request>(json!({"do": "list"})).unwrap(),
            Request::List
        );
        assert!(
            serde_json::from_value::<Request>(json!({"do": "stop", "owner": 1, "x": 2})).is_err()
        );
        assert!(serde_json::from_value::<Request>(json!({"do": "rm"})).is_err());
    }

    #[test]
    fn answers_become_values_or_refusals() {
        assert_eq!(
            parse_answer("{\"ok\":true,\"state\":\"running\"}\n").unwrap()["state"],
            "running"
        );
        let refused =
            parse_answer(r#"{"ok":false,"code":"preparing","message":"wait"}"#).unwrap_err();
        assert_eq!(
            (refused.code.as_str(), refused.message.as_str()),
            ("preparing", "wait")
        );
        assert_eq!(parse_answer("").unwrap_err().code, "unavailable");
        assert_eq!(
            parse_answer(r#"{"ok":false}"#).unwrap_err().code,
            "unavailable"
        );
    }
}

#[cfg(test)]
mod e2e;

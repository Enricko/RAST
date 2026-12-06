//! Terminal: administrator shells on the server itself.
//!
//! The web server runs as the unprivileged service account, so the shells
//! come from a separate root service, `rast-terminal.service` (`rast terminal
//! helper`), that the server owner turns on once with `sudo rast terminal
//! enable` ([`unit`]). Nothing gives a browser a root shell until then.
//!
//! The helper listens on a Unix socket ([`socket_path`]) that only the RAST
//! service account (and root) may use: the directory and socket belong to its
//! group and every connection's peer uid is checked. The web server decides
//! who is an administrator; the helper keeps each shell's owner and only lets
//! that account list, reattach or end it.
//!
//! Shells outlive their browser tab: closing the page or losing the network
//! only detaches the viewer, and the shell keeps running with its recent
//! output kept ([`SCROLLBACK`]) for the next attach. A shell ends when it
//! exits, when its tab is closed, after [`DETACHED_IDLE`] without a viewer or
//! output, when its owner stops being an administrator, or when the helper
//! stops.
//!
//! Wire format: one JSON request line ([`Request`]), one JSON response line;
//! `run` answers with the command's output once it ends;
//! `open` and `attach` then switch to the binary frames of
//! [`crate::docker::exec`] (data, resize, exit, close = end the shell,
//! detached = another window took the shell over). Ending the connection
//! without a close frame detaches.
//!
//! The root helper also works on the server's own files for File Station's
//! Server folders ([`Request::Files`], [`files`]); its status says `files`
//! when it does. The web server decides who may (administrators, and the
//! accounts an administrator allowed).

pub mod files;
pub mod helper;
pub mod unit;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{
        unix::{OwnedReadHalf, OwnedWriteHalf},
        UnixStream,
    },
};

use crate::docker::exec::read_line_capped;

/// Where the helper listens unless `RAST_TERMINAL_SOCKET` says otherwise.
pub const DEFAULT_SOCKET: &str = "/run/rast-terminal/helper.sock";
/// The account allowed to connect unless `RAST_TERMINAL_PEER_USER` says
/// otherwise (the account `rast.service` runs as).
pub const DEFAULT_PEER_USER: &str = "rast";
/// Shells open at the same time on this server.
pub const MAX_SESSIONS: usize = 8;
/// Recent output kept per shell and replayed on attach.
pub const SCROLLBACK: usize = 256 * 1024;
/// A shell without a viewer and without output for this long is ended.
pub const DETACHED_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// Largest request or response line.
pub(crate) const MAX_LINE: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest a `run` command may take.
pub const MAX_RUN_SECS: u32 = 1800;
/// Longest `run` command line.
pub const MAX_RUN_COMMAND: usize = 32 * 1024;
/// At most this many environment variables go with one `run`.
pub const MAX_RUN_ENV: usize = 32;
/// The environment of one `run`, names and values together.
pub const MAX_RUN_ENV_BYTES: usize = 16 * 1024;
/// Output kept per stream of a `run` command.
pub const RUN_OUTPUT: usize = 64 * 1024;
/// Largest `run` answer line (output escaped as JSON).
const MAX_RUN_LINE: usize = 1024 * 1024;
/// Largest hardware probe answer line.
const MAX_HARDWARE_LINE: usize = 1024 * 1024;

/// The helper's socket (`RAST_TERMINAL_SOCKET`, for tests and development).
pub fn socket_path() -> PathBuf {
    std::env::var_os("RAST_TERMINAL_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET))
}

/// A request from the web server (or `rast terminal status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Is the helper running? Answers `{version, sessions, max}`.
    Status,
    /// The account's shells.
    List { user: i64 },
    /// Start a shell for the account and attach to it.
    Open {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
        cols: u16,
        rows: u16,
    },
    /// Attach to one of the account's shells (its recent output first).
    Attach {
        user: i64,
        session: String,
        cols: u16,
        rows: u16,
    },
    /// End one of the account's shells.
    Kill { user: i64, session: String },
    /// End every shell of the account (it lost access) and clean up after
    /// them (sandboxes: remove the account's container).
    KillUser { user: i64 },
    /// Accounts that have shells open: `{owners: [id, …]}`.
    Owners,
    /// Get ready to open shells for the account without waiting (sandboxes:
    /// build the image). Answers like `status`.
    Prepare {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
    },
    /// Run one command for the account in a fresh login shell without a
    /// terminal (RAST AI's shell tool) and answer [`RunOutput`] when it
    /// ends; it is stopped after `timeoutSecs`.
    Run {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
        command: String,
        #[serde(rename = "timeoutSecs")]
        timeout_secs: u32,
        /// Keep the answer under this id (see [`valid_run_id`]) for
        /// [`Request::RunResult`]: the command runs to its end even when the
        /// one who asked goes away (RAST restarting), and its answer waits.
        #[serde(default, rename = "runId", skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// Variables the command gets besides its login shell's own (see
        /// [`valid_env`]), such as an account's tokens: kept out of the
        /// command's text, which `ps` shows everyone. Host shells only.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// The answer of the account's command started with `runId`, once it
    /// ended (waiting up to `waitSecs`): `{state: "done", …RunOutput}`, or
    /// `{state: "running"}`; refused `unknown_run` when no such command ran
    /// in the last hour.
    RunResult {
        user: i64,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "waitSecs")]
        wait_secs: u32,
    },
    /// Work on the server's own files as root for the account (File
    /// Station's Server folders). Only the root helper serves it; its status
    /// says `files` then.
    Files { user: i64, action: FileAction },
    /// Test encodes and device queries for `rast.service`'s hardware report
    /// (`docs/BROWSER-DESIGN.md` §15.4). Takes no parameters: the helper
    /// finds the devices itself. Only the root helper serves it; its status
    /// says `hardware` then.
    Hardware { action: HardwareAction },
}

/// The version of [`HardwareAction`] the root helper serves (its status'
/// `hardware`).
pub const HARDWARE_VERSION: u32 = 1;

/// What [`Request::Hardware`] does. No variant has a field: nothing from a
/// request reaches a device path or an argument list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HardwareAction {
    /// Run the probe (or join the one that runs) and answer
    /// [`crate::hardware::probe::Answer`]. An empty struct variant, not a
    /// unit one: serde's `deny_unknown_fields` ignores extra fields next to
    /// the tag of a unit variant.
    Probe {},
}

/// The version of [`FileAction`] the root helper serves (its status' `files`).
pub const FILES_VERSION: u32 = 1;
/// The most bytes one [`FileAction::Read`] answers with.
pub const MAX_FILE_READ: u64 = 1 << 40;

/// What [`Request::Files`] does. Paths are absolute server paths
/// ([`valid_server_path`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum FileAction {
    /// A folder's entries: `{entries: [FileStat…], truncated, unnamed}`.
    List { path: String },
    /// One entry: `{entry: FileStat}`.
    Stat { path: String },
    /// `{size, length}`, then `length` raw bytes of the file from `offset`.
    Read {
        path: String,
        offset: u64,
        length: u64,
    },
    /// A new folder, owned like the folder it is in: `{entry}`.
    Mkdir { path: String },
    /// The web server's uploaded file `from` becomes `to`: a new file is
    /// owned like its folder (mode 644), a replaced one keeps its owner and
    /// mode, and a link is written through. `from` is gone afterwards.
    Put {
        from: String,
        to: String,
        overwrite: bool,
    },
    /// Copy `from` to the new path `to`; new items are owned like `to`'s
    /// folder. With `owner` (copies into RAST's own storage) everything
    /// belongs to it instead, and links and special files stay behind:
    /// `{entry, skipped}`.
    Copy {
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<FileOwner>,
    },
    /// Move `from` to the new path `to` (owners kept): `{entry}`.
    Move { from: String, to: String },
    /// Delete for good, folders with everything in them.
    Delete { path: String },
    /// `{bytes, entries}` under `path` (links not followed, one file system).
    Size { path: String },
}

/// The owner of copies into RAST's storage (RAST's service account).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOwner {
    pub uid: u32,
    pub gid: u32,
}

/// One entry of a server folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStat {
    pub name: String,
    /// `dir` or `file`: what a link leads to (`file` for broken links and
    /// special files).
    pub kind: String,
    pub size: u64,
    /// Unix milliseconds.
    pub modified: i64,
    /// Permission bits (`0o644` …).
    pub mode: u32,
    pub owner: String,
    pub group: String,
    /// A symbolic link's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `socket`, `fifo`, `char`, `block`, or `broken` (a link to nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special: Option<String>,
}

/// An absolute server path without `.`, `..`, empty parts or NUL (`/` is
/// the server's root).
pub fn valid_server_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    path.len() <= 4096
        && path.starts_with('/')
        && !path.contains('\0')
        && path[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part.len() <= 255)
}

/// A run id: 1-64 letters, digits, `-` and `_`.
/// A `run`'s environment variables: at most [`MAX_RUN_ENV`], named with
/// letters, digits and `_` (not starting with a digit, 64 at most), with
/// [`MAX_RUN_ENV_BYTES`] of names and values in all and no NUL.
pub fn valid_env(env: &BTreeMap<String, String>) -> bool {
    let name = |name: &str| {
        let mut chars = name.chars();
        name.len() <= 64
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    env.len() <= MAX_RUN_ENV
        && env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() <= MAX_RUN_ENV_BYTES
        && env.iter().all(|(k, v)| name(k) && !v.contains('\0'))
}

pub fn valid_run_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What a `run` command printed and how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOutput {
    /// `None` when it was stopped (timed out or killed by a signal).
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Output beyond [`RUN_OUTPUT`] per stream was left out.
    pub truncated: bool,
    pub timed_out: bool,
    /// The helper is from before environments (RAST 0.9.24): the command
    /// ran without the `env` it was asked with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub env_dropped: bool,
}

/// One shell, as listed to its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    /// 1, 2, 3 … per account, for tab names.
    pub number: u32,
    /// Unix milliseconds.
    pub created_at: i64,
    /// A browser window shows it right now.
    pub attached: bool,
    /// The program in the foreground (`bash`, `htop`, …), when known.
    #[serde(default)]
    pub program: String,
}

/// Session ids are 16 lowercase hex characters.
pub fn valid_session_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Why the helper could not be used.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The helper is not installed or not running.
    #[error("the terminal helper is not running (turn it on with `sudo rast terminal enable`)")]
    Off,
    /// The helper refused the request.
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("terminal helper: {0}")]
    Io(String),
}

/// An attached shell: frames flow over `reader`/`writer`.
pub struct HostSession {
    pub info: SessionInfo,
    pub reader: BufReader<OwnedReadHalf>,
    pub writer: OwnedWriteHalf,
}

/// The web server's side of a helper socket (the root helper's, or the
/// Docker worker's for sandboxes).
#[derive(Debug, Clone)]
pub struct TerminalClient {
    socket: PathBuf,
    /// How long `open` may take to answer (starting a sandbox container).
    open_timeout: Duration,
}

impl Default for TerminalClient {
    fn default() -> Self {
        Self::new(socket_path())
    }
}

impl TerminalClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            open_timeout: RESPONSE_TIMEOUT,
        }
    }

    /// Wait up to `timeout` for `open` to answer.
    pub fn with_open_timeout(mut self, timeout: Duration) -> Self {
        self.open_timeout = timeout;
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn request(
        &self,
        request: &Request,
    ) -> Result<(Value, BufReader<OwnedReadHalf>, OwnedWriteHalf), TerminalError> {
        let stream =
            match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&self.socket)).await {
                Err(_) => return Err(TerminalError::Io("connecting timed out".into())),
                Ok(Err(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    return Err(TerminalError::Off)
                }
                Ok(Err(error)) => return Err(TerminalError::Io(error.to_string())),
                Ok(Ok(stream)) => stream,
            };
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(request).map_err(|e| TerminalError::Io(e.to_string()))?;
        line.push(b'\n');
        write
            .write_all(&line)
            .await
            .map_err(|e| TerminalError::Io(e.to_string()))?;
        let mut reader = BufReader::new(read);
        let (wait, cap) = match request {
            Request::Open { .. } => (self.open_timeout, MAX_LINE),
            // Starting a sandbox, then the command itself.
            Request::Run { timeout_secs, .. } => (
                self.open_timeout + Duration::from_secs(u64::from(*timeout_secs) + 15),
                MAX_RUN_LINE,
            ),
            Request::RunResult { wait_secs, .. } => (
                RESPONSE_TIMEOUT + Duration::from_secs(u64::from(*wait_secs)),
                MAX_RUN_LINE,
            ),
            // Copies, moves and deletes of whole folders take their time;
            // a long listing answers in one line.
            Request::Files { action, .. } => match action {
                FileAction::Copy { .. }
                | FileAction::Move { .. }
                | FileAction::Delete { .. }
                | FileAction::Size { .. }
                | FileAction::Put { .. } => {
                    (Duration::from_secs(u64::from(MAX_RUN_SECS)), MAX_LINE)
                }
                _ => (Duration::from_secs(60), MAX_RUN_LINE * 16),
            },
            // The probe's budget and the units' last wait; one short line.
            Request::Hardware { .. } => (
                crate::hardware::probe::BUDGET + Duration::from_secs(20),
                MAX_HARDWARE_LINE,
            ),
            _ => (RESPONSE_TIMEOUT, MAX_LINE),
        };
        let answer = tokio::time::timeout(wait, read_line_capped(&mut reader, cap))
            .await
            .map_err(|_| TerminalError::Io("no answer".into()))?
            .map_err(|e| TerminalError::Io(e.to_string()))?
            .ok_or_else(|| TerminalError::Io("the helper closed the connection".into()))?;
        let value: Value =
            serde_json::from_slice(&answer).map_err(|e| TerminalError::Io(e.to_string()))?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(TerminalError::Refused {
                code: value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("error")
                    .to_string(),
                message: value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("the terminal helper refused the request")
                    .to_string(),
            });
        }
        Ok((value, reader, write))
    }

    /// `{version, sessions, max}` when the helper runs.
    pub async fn status(&self) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::Status).await?.0)
    }

    /// Do `action` on the server's files as root for `user` (see
    /// [`Request::Files`]); [`FileAction::Read`] goes through [`Self::read_file`].
    pub async fn files(&self, user: i64, action: FileAction) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::Files { user, action }).await?.0)
    }

    /// The hardware probe's answer (waits for one that runs): test encodes
    /// and device queries as root, in transient units. An older helper
    /// refuses; check `status`' `hardware` first.
    pub async fn hardware_probe(&self) -> Result<crate::hardware::probe::Answer, TerminalError> {
        let (value, ..) = self
            .request(&Request::Hardware {
                action: HardwareAction::Probe {},
            })
            .await?;
        serde_json::from_value(value).map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// Read `length` bytes of a server file from `offset`: its `{size,
    /// length}`, and the stream the bytes come on.
    pub async fn read_file(
        &self,
        user: i64,
        path: &str,
        offset: u64,
        length: u64,
    ) -> Result<(Value, BufReader<OwnedReadHalf>), TerminalError> {
        let (value, reader, _writer) = self
            .request(&Request::Files {
                user,
                action: FileAction::Read {
                    path: path.to_string(),
                    offset,
                    length: length.min(MAX_FILE_READ),
                },
            })
            .await?;
        Ok((value, reader))
    }

    pub async fn list(&self, user: i64) -> Result<Vec<SessionInfo>, TerminalError> {
        let (value, ..) = self.request(&Request::List { user }).await?;
        serde_json::from_value(value.get("sessions").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    pub async fn kill(&self, user: i64, session: &str) -> Result<(), TerminalError> {
        self.request(&Request::Kill {
            user,
            session: session.to_string(),
        })
        .await
        .map(|_| ())
    }

    /// End every shell of `user`; returns how many were open.
    pub async fn kill_user(&self, user: i64) -> Result<u64, TerminalError> {
        let (value, ..) = self.request(&Request::KillUser { user }).await?;
        Ok(value.get("killed").and_then(Value::as_u64).unwrap_or(0))
    }

    /// Accounts that have shells open.
    pub async fn owners(&self) -> Result<Vec<i64>, TerminalError> {
        let (value, ..) = self.request(&Request::Owners).await?;
        serde_json::from_value(value.get("owners").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// Get ready to open shells for `user` (answers like `status`).
    pub async fn prepare(&self, user: i64, user_name: &str) -> Result<Value, TerminalError> {
        Ok(self
            .request(&Request::Prepare {
                user,
                user_name: user_name.to_string(),
            })
            .await?
            .0)
    }

    /// Run `command` for `user` (see [`Request::Run`]).
    pub async fn run(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
    ) -> Result<RunOutput, TerminalError> {
        self.run_kept(user, user_name, command, timeout_secs, None)
            .await
    }

    /// [`Self::run`], its answer kept under `run_id` for
    /// [`Self::run_result`]. A helper from before kept runs is asked
    /// without the id (it refuses the request before running anything).
    pub async fn run_kept(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
        run_id: Option<&str>,
    ) -> Result<RunOutput, TerminalError> {
        self.run_with(
            user,
            user_name,
            command,
            timeout_secs,
            run_id,
            &BTreeMap::new(),
        )
        .await
    }

    /// [`Self::run_kept`] with environment variables (see
    /// [`Request::Run`]). An older helper reads no request with what it
    /// does not know: it is asked again without the environment
    /// ([`RunOutput::env_dropped`]), then without the run id.
    pub async fn run_with(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
        run_id: Option<&str>,
        env: &BTreeMap<String, String>,
    ) -> Result<RunOutput, TerminalError> {
        let none = BTreeMap::new();
        let mut tries = vec![(run_id, env)];
        if !env.is_empty() {
            tries.push((run_id, &none));
        }
        if run_id.is_some() {
            tries.push((None, &none));
        }
        let last = tries.len() - 1;
        for (index, (run_id, vars)) in tries.into_iter().enumerate() {
            let ask = Request::Run {
                user,
                user_name: user_name.to_string(),
                command: command.to_string(),
                timeout_secs: timeout_secs.clamp(1, MAX_RUN_SECS),
                run_id: run_id.map(str::to_string),
                env: vars.clone(),
            };
            match self.request(&ask).await {
                Err(TerminalError::Refused { code, message })
                    if code == "invalid" && message == "malformed request" && index < last => {}
                Err(error) => return Err(error),
                Ok((value, ..)) => {
                    let mut output: RunOutput = serde_json::from_value(value)
                        .map_err(|e| TerminalError::Io(e.to_string()))?;
                    output.env_dropped = !env.is_empty() && vars.is_empty();
                    return Ok(output);
                }
            }
        }
        Err(TerminalError::Io("the helper read no request".into()))
    }

    /// The answer of the command started with `run_id` (see
    /// [`Request::RunResult`]): `None` while it still runs after
    /// `wait_secs`.
    pub async fn run_result(
        &self,
        user: i64,
        run_id: &str,
        wait_secs: u32,
    ) -> Result<Option<RunOutput>, TerminalError> {
        let (value, ..) = self
            .request(&Request::RunResult {
                user,
                run_id: run_id.to_string(),
                wait_secs: wait_secs.min(MAX_RUN_SECS),
            })
            .await?;
        if value.get("state").and_then(Value::as_str) == Some("running") {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    pub async fn open(
        &self,
        user: i64,
        user_name: &str,
        cols: u16,
        rows: u16,
    ) -> Result<HostSession, TerminalError> {
        self.session(&Request::Open {
            user,
            user_name: user_name.to_string(),
            cols,
            rows,
        })
        .await
    }

    pub async fn attach(
        &self,
        user: i64,
        session: &str,
        cols: u16,
        rows: u16,
    ) -> Result<HostSession, TerminalError> {
        self.session(&Request::Attach {
            user,
            session: session.to_string(),
            cols,
            rows,
        })
        .await
    }

    async fn session(&self, request: &Request) -> Result<HostSession, TerminalError> {
        let (value, reader, writer) = self.request(request).await?;
        let info = serde_json::from_value(value.get("session").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))?;
        Ok(HostSession {
            info,
            reader,
            writer,
        })
    }
}

/// End every shell of an account that is no longer an administrator (role
/// change, deactivation, deletion). Best effort: nothing to do when the
/// helper is off.
pub async fn end_shells_of(user: i64) {
    match TerminalClient::default().kill_user(user).await {
        Ok(0) | Err(TerminalError::Off) => {}
        Ok(killed) => tracing::info!(
            user,
            killed,
            "ended the terminals of a former administrator"
        ),
        Err(error) => tracing::warn!(user, error = %error, "could not end the account's terminals"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_strict() {
        let open: Request = serde_json::from_str(
            r#"{"op":"open","user":1,"userName":"admin","cols":80,"rows":24}"#,
        )
        .unwrap();
        assert_eq!(
            open,
            Request::Open {
                user: 1,
                user_name: "admin".into(),
                cols: 80,
                rows: 24
            }
        );
        let kill: Request = serde_json::from_str(r#"{"op":"kill-user","user":7}"#).unwrap();
        assert_eq!(kill, Request::KillUser { user: 7 });
        let probe: Request =
            serde_json::from_str(r#"{"op":"hardware","action":{"do":"probe"}}"#).unwrap();
        assert_eq!(
            probe,
            Request::Hardware {
                action: HardwareAction::Probe {}
            }
        );
        assert_eq!(
            serde_json::to_string(&probe).unwrap(),
            r#"{"op":"hardware","action":{"do":"probe"}}"#
        );
        for bad in [
            // Extra fields, paths, devices, elements and commands.
            r#"{"op":"hardware","action":{"do":"probe","device":"/dev/dri/renderD128"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","path":"/etc/shadow"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","element":"x264enc"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","command":"id"}}"#,
            r#"{"op":"hardware","action":{"do":"probe"},"user":1}"#,
            r#"{"op":"hardware","action":{"do":"probe"},"path":"/dev/null"}"#,
            r#"{"op":"hardware","action":{"do":"exec","command":"id"}}"#,
            r#"{"op":"hardware","action":{"do":"nvml"}}"#,
            r#"{"op":"hardware","action":{"do":"Probe"}}"#,
            r#"{"op":"hardware","action":{}}"#,
            r#"{"op":"hardware","action":"probe"}"#,
            r#"{"op":"hardware"}"#,
            r#"{"op":"hardware","do":"probe"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        for bad in [
            r#"{"op":"exec","cmd":"id"}"#,
            r#"{"op":"open","user":1,"userName":"a","cols":80,"rows":24,"command":"id"}"#,
            r#"{"op":"attach","user":1,"cols":80,"rows":24}"#,
            r#"{"op":"list"}"#,
            r#"{"user":1}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn session_ids_are_checked() {
        assert!(valid_session_id("0123456789abcdef"));
        for bad in [
            "",
            "0123456789ABCDEF",
            "0123456789abcde",
            "../../etc/passwd",
            "0123456789abcdefg",
        ] {
            assert!(!valid_session_id(bad), "{bad}");
        }
    }
}

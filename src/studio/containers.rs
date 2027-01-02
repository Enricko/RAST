//! Web Apps' containers: what the web server asks of the Docker worker
//! ([`crate::worker`], `webapps.rs`) over `<run dir>/webapps.sock`, one JSON
//! line each way, and the web server's client. Before its answer to
//! [`Request::Image`] the worker sends what Docker says, in lines of its own
//! ([`log_line`]), and the files a build makes ([`data_line`]): RAST adds
//! them to the release's build log and folder, as the worker may only read
//! the releases.
//!
//! The worker trusts nothing it is sent as a path: an app is its project's
//! id, a release its number, and their folders are
//! `<data_dir>/webapps/<app>/releases/<number>`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};

use crate::{
    codeserver::{parse_answer, Refused},
    docker::{exec::read_line_capped, TerminalSession},
    resources::Limits,
    server_mysql::Place,
};

/// The longest line the worker sends.
const MAX_ANSWER: usize = 2 * 1024 * 1024;
/// The most the files a build makes weigh together.
const MAX_MADE: u64 = 4 << 30;
/// How long the worker may take to open a terminal.
const TERMINAL_WAIT: Duration = Duration::from_secs(30);

/// The port an app listens on inside its container (`$PORT`).
pub const APP_PORT: u16 = 8080;
/// Where a release's files are inside its container.
pub const APP_MOUNT: &str = "/app";
/// Where the app keeps what outlives a deploy (`$DATA_DIR`).
pub const DATA_MOUNT: &str = "/data";
/// How long a build may take.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How long what runs beside an app may take until it is ready: a database
/// makes its files the first time.
pub const SERVICE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// How long a command before going live may run.
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The longest a command may ask for.
pub const MAX_EXEC_MINUTES: u32 = 6 * 60;

/// How long a command may run in a release.
pub fn exec_timeout(minutes: Option<u32>) -> Duration {
    minutes.map_or(EXEC_TIMEOUT, |minutes| {
        Duration::from_secs(u64::from(minutes.clamp(1, MAX_EXEC_MINUTES)) * 60)
    })
}
pub const MAX_ENV: usize = 200;
pub const MAX_ENV_BYTES: usize = 48 * 1024;
pub const MAX_COMMAND: usize = 4096;

/// The worker's socket for Web Apps.
pub fn control_socket(worker_socket: &Path) -> PathBuf {
    worker_socket.with_file_name("webapps.sock")
}

/// `<data_dir>/webapps`.
pub fn root(data_dir: &Path) -> PathBuf {
    data_dir.join("webapps")
}

pub fn app_dir(data_dir: &Path, app: &str) -> PathBuf {
    root(data_dir).join(app)
}

pub fn release_dir(data_dir: &Path, app: &str, release: u32) -> PathBuf {
    app_dir(data_dir, app)
        .join("releases")
        .join(release.to_string())
}

/// The name of a background program as it may end a container's name.
pub fn valid_part(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What runs beside an app as long as the app does, whichever release of it
/// is live: its database, say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Service {
    /// A public image, such as `postgres:18`.
    pub image: String,
    /// What it runs, word by word; empty: what its image says.
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Where it keeps its data in the container; empty: it keeps none.
    pub data: String,
    /// A command that works once it is ready, run beside it.
    pub ready: String,
    pub limits: Limits,
}

impl Service {
    /// Why RAST does not run this.
    pub fn check(&self) -> Result<(), String> {
        if !image_name(&self.image) {
            return Err("give the name of an image, such as postgres:18".into());
        }
        let long = |text: &str| text.len() > MAX_COMMAND || text.contains('\0');
        let words = &self.command;
        if words.len() > 64 || words.iter().any(|word| long(word)) || long(&self.ready) {
            return Err("a command is too long".into());
        }
        let data = self.data.strip_prefix('/');
        let inside = data.is_some_and(|path| {
            path.len() <= 200
                && path.split('/').all(|one| {
                    !matches!(one, "" | "." | "..")
                        && one
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
        });
        if !self.data.is_empty() && !inside {
            return Err("its data is in a folder of its own, such as /var/lib/data".into());
        }
        check_env(&self.env)
    }

    /// What makes one of these another one: all but its limits, which
    /// change while it runs.
    pub fn digest(&self) -> String {
        let same = Self {
            limits: Limits::NONE,
            ..self.clone()
        };
        let text = serde_json::to_vec(&same).unwrap_or_default();
        let digest = ring::digest::digest(&ring::digest::SHA256, &text);
        digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Whether this names an image as Docker writes it: a registry and folders, a
/// name, a tag, a digest.
pub fn image_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b);
    (1..=300).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(plain)
        && !name.ends_with([':', '/', '@'])
        && !name.contains("//")
        && !name.contains("..")
}

/// The folder of what runs beside an app: its data in `data`, and in
/// `share` what RAST hands it or takes from it ([`SHARE_MOUNT`]).
pub fn service_dir(data_dir: &Path, app: &str, name: &str) -> PathBuf {
    app_dir(data_dir, app).join("services").join(name)
}

/// Where a copy of a database is written, or read, in its container.
pub const SHARE_MOUNT: &str = "/rast";

/// A project's id as it may name a folder and a container: a UUID.
pub fn valid_app(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.as_hyphenated().to_string() == id)
}

/// A variable's name an app may have: RAST sets a few itself, and the Docker
/// command the worker runs reads others.
pub fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let plain = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= 128;
    plain
        && !matches!(
            name,
            "PATH" | "HOME" | "PORT" | "HOST" | "DATA_DIR" | "SHELL" | "USER" | "TMPDIR"
        )
        && !["DOCKER_", "LD_", "RAST_", "COMPOSE_", "BUILDKIT_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Why these variables cannot be an app's.
pub fn check_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    if env.len() > MAX_ENV {
        return Err(format!("an app may have at most {MAX_ENV} variables"));
    }
    if let Some(name) = env.keys().find(|name| !valid_env_name(name)) {
        return Err(format!(
            "\"{name}\" cannot be a variable's name: use letters, digits and _, and none of the names RAST sets itself (PORT, HOST, PATH, HOME, DATA_DIR, RAST_…)"
        ));
    }
    if env.values().any(|value| value.contains('\0')) {
        return Err("a variable's value cannot contain a NUL character".into());
    }
    if env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_ENV_BYTES {
        return Err("the variables are too large together".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Run `command` once in the release's folder; what it prints goes to
    /// the release's `build.log`: `{exit}`. `tests`: the release's tests,
    /// after its build, added to the same log.
    Build {
        app: String,
        release: u32,
        command: String,
        env: BTreeMap<String, String>,
        limits: Limits,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tests: bool,
        /// What it runs in ([`crate::studio::plan::Plan::image`]).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        image: String,
    },
    /// Start the release, next to one that runs already: `{port}`, on this
    /// server's loopback address.
    Run {
        app: String,
        release: u32,
        command: String,
        env: BTreeMap<String, String>,
        limits: Limits,
        /// What it runs in ([`crate::studio::plan::Plan::image`]).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        image: String,
        /// Where its MySQL database is, if it has one: the app's socket
        /// folder for that server is mounted at
        /// [`crate::studio::mysql::SOCKET_DIR`], read-only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<Place>,
        /// The port the app listens on, when that is not `$PORT`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        /// A background program beside the release's own container, by this
        /// name ([`valid_part`]): nobody reaches it from outside, and Docker
        /// starts it again when it ends.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        part: String,
    },
    /// The background programs of a release: `{programs: [Program…]}`.
    Programs { app: String, release: u32 },
    /// Run this beside the app from now on, where the app's containers find
    /// it by its name ([`valid_part`]), and wait until it is ready: `{made}`,
    /// false when it was there as it should be.
    Service {
        app: String,
        name: String,
        service: Box<Service>,
    },
    /// What runs beside the app, or beside every app:
    /// `{services: [Beside…]}`.
    Services {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },
    /// Stop and remove what runs beside the app, or one of it; the data
    /// stays.
    EndServices {
        app: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        name: String,
    },
    /// The ports the program in the release's container listens on, and the
    /// one RAST reaches it on: `{published, ports: [Listening…]}`
    /// ([`super::images::Listening`]).
    Ports { app: String, release: u32 },
    /// It works: keep it running, also after the server restarts, and stop
    /// the app's other releases.
    Keep {
        app: String,
        release: u32,
        /// Another release that goes on too: the staged one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        also: Option<u32>,
    },
    /// Stop and remove one release, or every one of the app (but `except`).
    Stop {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        except: Option<u32>,
        /// Only their background programs; the releases go on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        parts: bool,
    },
    /// Run `command` once in the release's running container, in `/app`:
    /// `{success, output}`.
    Exec {
        app: String,
        release: u32,
        command: String,
        /// What it runs in ([`crate::studio::plan::Plan::image`]).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        image: String,
        /// How long it may take; without a word of it [`EXEC_TIMEOUT`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minutes: Option<u32>,
        /// In what runs beside the app under this name, whatever the
        /// release.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        service: String,
    },
    /// Make the release's image, from the Dockerfile in its folder or from
    /// the text in `from`: [`log_line`]s with what the builder says,
    /// [`data_line`]s with the files it makes, then `{success, error}`. The
    /// build of a text stops when this connection does.
    Image {
        app: String,
        release: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<Box<ImageFrom>>,
    },
    /// Look at the release's files, in its folder `root`, and say how to
    /// build and start them: `{success, error, plan, info, said}`. `config`
    /// is what Railpack is told besides, as its `railpack.json`.
    Plan {
        app: String,
        release: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        root: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        config: String,
        /// The versions it had before ([`super::images::clean_versions`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        versions: Vec<String>,
    },
    /// Remove the images made for one release, or for every one of the app.
    DropImages {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release: Option<u32>,
    },
    /// What the images made for the app take on the disk: `{bytes}`.
    ImageSizes { app: String },
    /// Fetch a public repository's branch into the release: its files to
    /// the release's `source` folder, its commit to `source.commit`, and
    /// what Git says to the build log: `{success, error}`.
    Git {
        app: String,
        release: u32,
        url: String,
        branch: String,
    },
    /// What the release printed last, or a background program of it:
    /// `{lines}`.
    Logs {
        app: String,
        release: u32,
        lines: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        part: String,
        /// Of what runs beside the app under this name, whatever the
        /// release.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        service: String,
    },
    /// A shell in the release's running container, as the app runs there:
    /// after the answer, `{container}`, the same connection carries the
    /// frames of [`crate::docker::exec`] until the shell ends.
    Terminal {
        app: String,
        release: u32,
        /// What it runs in ([`crate::studio::plan::Plan::image`]).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        image: String,
        cols: u16,
        rows: u16,
    },
    /// Change the memory and CPU limits of a running release container in
    /// place (`docker update`): `{running, memory}`.
    Resize {
        app: String,
        release: u32,
        limits: Limits,
    },
    /// `{containers: [Listed…]}`.
    List,
}

/// An image built from a text ([`Request::Image`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImageFrom {
    pub dockerfile: String,
    /// What stays out of it ([`super::images::ignore_file`]); empty: what the
    /// project's own `.dockerignore` says.
    pub ignore: String,
    /// The folder of the release's files it is built in; empty: all of them.
    pub root: String,
    /// The stage it stops at; empty: the last one.
    pub target: String,
    /// What the build may read from one secret file.
    pub variables: BTreeMap<String, String>,
    pub output: ImageOutput,
}

/// What a build makes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageOutput {
    /// The release's image.
    #[default]
    Image,
    /// The files of its last stage, sent to RAST.
    Files,
    /// Nothing: whether it works is what is asked (the tests).
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub app: String,
    pub release: u32,
    pub running: bool,
    #[serde(default)]
    pub port: Option<u16>,
    /// Which background program of the release it is; empty: none, it is the
    /// release's own container.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
}

/// A background program of a release, as Docker sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub running: bool,
    /// How often it ended and was started again.
    pub restarts: u32,
    /// What it ended with the last time.
    pub code: i64,
}

/// What runs beside an app ([`Service`]), as Docker sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beside {
    pub app: String,
    pub name: String,
    pub image: String,
    pub running: bool,
    /// How often it ended and was started again.
    pub restarts: u32,
    /// What it ended with the last time.
    pub code: i64,
}

/// How long RAST waits for the worker's answer: a little longer than the
/// worker lets the request run. An image is built from a Dockerfile, which
/// downloads its base image first, as long as a build may take; one from a
/// text may wait as long for the builds before it.
fn answer_within(request: &Request) -> Duration {
    match request {
        Request::Image { from: Some(_), .. } | Request::Plan { .. } => {
            BUILD_TIMEOUT * 2 + Duration::from_secs(60)
        }
        Request::Build { .. } | Request::Image { .. } => BUILD_TIMEOUT + Duration::from_secs(60),
        // Its image may have to be fetched first.
        Request::Service { .. } => BUILD_TIMEOUT + SERVICE_TIMEOUT + Duration::from_secs(120),
        Request::Exec { minutes, .. } => exec_timeout(*minutes) + Duration::from_secs(60),
        Request::Git { .. } => EXEC_TIMEOUT + Duration::from_secs(60),
        // A database writes down what it has, after the app's own programs.
        Request::Stop { .. } | Request::EndServices { .. } => Duration::from_secs(240),
        _ => Duration::from_secs(90),
    }
}

/// A part of a build's log, or of the files it makes, on its way from the
/// worker to RAST.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Part {
    Log(String),
    Data(String),
}

/// The line that carries `text` to the release's build log.
pub fn log_line(text: &str) -> String {
    let mut line = json!({ "log": text }).to_string();
    line.push('\n');
    line
}

/// The line that carries a part of the files a build makes.
pub fn data_line(bytes: &[u8]) -> String {
    let mut line = json!({ "data": BASE64.encode(bytes) }).to_string();
    line.push('\n');
    line
}

/// Where the parts of a build go as they come.
#[derive(Default)]
struct Taken<'a> {
    log: Option<&'a Path>,
    /// A new file for the files it makes, as a tar archive.
    files: Option<&'a Path>,
}

#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(worker_socket: &Path) -> Self {
        Self {
            socket: control_socket(worker_socket),
        }
    }

    pub async fn call(&self, request: &Request) -> Result<Value, Refused> {
        self.ask(request, Taken::default()).await
    }

    /// Make the release's image ([`Request::Image`]); what Docker says is
    /// added to the build log in `folder`, the release's, as it comes.
    pub async fn image(&self, app: &str, release: u32, folder: &Path) -> Result<Value, Refused> {
        let request = Request::Image {
            app: app.to_string(),
            release,
            from: None,
        };
        let log = folder.join("build.log");
        let taken = Taken {
            log: Some(&log),
            files: None,
        };
        self.ask(&request, taken).await
    }

    /// Build the release's image, or its files, from a text; its log is added
    /// to the one in `folder`, the release's, and the files it makes come as
    /// a tar archive at `files`. Dropping the call stops the build.
    pub async fn image_from(
        &self,
        app: &str,
        release: u32,
        folder: &Path,
        from: ImageFrom,
        files: Option<&Path>,
    ) -> Result<Value, Refused> {
        let request = Request::Image {
            app: app.to_string(),
            release,
            from: Some(Box::new(from)),
        };
        let log = folder.join("build.log");
        let taken = Taken {
            log: Some(&log),
            files,
        };
        self.ask(&request, taken).await
    }

    async fn ask(&self, request: &Request, taken: Taken<'_>) -> Result<Value, Refused> {
        match tokio::time::timeout(answer_within(request), self.exchange(request, taken)).await {
            Ok(result) => result,
            Err(_) => Err(Refused {
                code: "unavailable".into(),
                message: "the Docker helper did not answer in time".into(),
            }),
        }
    }

    /// Open a shell in the release's running container
    /// ([`Request::Terminal`]); dropping the session hangs it up.
    pub async fn terminal(
        &self,
        app: &str,
        release: u32,
        image: &str,
        (cols, rows): (u16, u16),
    ) -> Result<TerminalSession, Refused> {
        let request = Request::Terminal {
            app: app.to_string(),
            release,
            image: image.to_string(),
            cols,
            rows,
        };
        let lost = |e: std::io::Error| Refused {
            code: "unavailable".into(),
            message: format!("lost the Docker helper: {e}"),
        };
        let open = async {
            let (read, mut write) = self.connect().await?.into_split();
            let mut line = serde_json::to_vec(&request).map_err(|e| Refused {
                code: "invalid".into(),
                message: e.to_string(),
            })?;
            line.push(b'\n');
            write.write_all(&line).await.map_err(lost)?;
            let mut reader = BufReader::new(read);
            let answer = read_line_capped(&mut reader, 64 * 1024)
                .await
                .map_err(lost)?
                .unwrap_or_default();
            let info = parse_answer(&String::from_utf8_lossy(&answer))?;
            Ok(TerminalSession {
                reader,
                writer: write,
                info,
            })
        };
        tokio::time::timeout(TERMINAL_WAIT, open)
            .await
            .unwrap_or_else(|_| {
                Err(Refused {
                    code: "unavailable".into(),
                    message: "the Docker helper did not open the terminal in time".into(),
                })
            })
    }

    async fn connect(&self) -> Result<UnixStream, Refused> {
        UnixStream::connect(&self.socket).await.map_err(|_| Refused {
            code: "off".into(),
            message: "apps with a build or a server need Docker: turn it on in App Center (Docker), then deploy again".into(),
        })
    }

    async fn exchange(&self, request: &Request, taken: Taken<'_>) -> Result<Value, Refused> {
        let mut log = match taken.log {
            // The file RAST readied, never a link in its place.
            Some(path) => Some(
                tokio::fs::OpenOptions::new()
                    .append(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)
                    .await
                    .map_err(|e| Refused {
                        code: "unavailable".into(),
                        message: format!("cannot write the build log: {e}"),
                    })?,
            ),
            None => None,
        };
        let unkept = |e: std::io::Error| Refused {
            code: "unavailable".into(),
            message: format!("cannot keep the files the build made: {e}"),
        };
        let mut files = match taken.files {
            Some(path) => Some(tokio::fs::File::create_new(path).await.map_err(unkept)?),
            None => None,
        };
        let stream = self.connect().await?;
        let lost = |e: std::io::Error| Refused {
            code: "unavailable".into(),
            message: format!("lost the Docker helper: {e}"),
        };
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(request).map_err(|e| Refused {
            code: "invalid".into(),
            message: e.to_string(),
        })?;
        line.push(b'\n');
        write.write_all(&line).await.map_err(lost)?;
        let mut reader = BufReader::new(read);
        let mut made = 0u64;
        loop {
            let line = read_line_capped(&mut reader, MAX_ANSWER)
                .await
                .map_err(lost)?
                .unwrap_or_default();
            let text = match serde_json::from_slice::<Part>(&line) {
                Ok(Part::Log(text)) => text,
                Ok(Part::Data(data)) => {
                    let bytes = BASE64.decode(data).map_err(|_| Refused {
                        code: "unavailable".into(),
                        message: "the Docker helper's answer cannot be read".into(),
                    })?;
                    made += bytes.len() as u64;
                    if made > MAX_MADE {
                        return Err(unkept(std::io::Error::other("they weigh more than 4 GiB")));
                    }
                    if let Some(file) = &mut files {
                        file.write_all(&bytes).await.map_err(unkept)?;
                    }
                    continue;
                }
                Err(_) => {
                    if let Some(file) = &mut files {
                        file.flush().await.map_err(unkept)?;
                    }
                    return parse_answer(&String::from_utf8_lossy(&line));
                }
            };
            // A full disk ends the log, not the build.
            if let Some(file) = &mut log {
                let written = async {
                    file.write_all(text.as_bytes()).await?;
                    file.flush().await
                };
                if let Err(error) = written.await {
                    tracing::warn!(%error, "cannot write a web app's build log");
                    log = None;
                }
            }
        }
    }

    pub async fn list(&self) -> Result<Vec<Listed>, Refused> {
        let value = self.call(&Request::List).await?;
        Ok(value
            .get("containers")
            .cloned()
            .and_then(|list| serde_json::from_value(list).ok())
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_beside_an_app_is_checked() {
        let postgres = Service {
            image: "postgres:18".into(),
            data: "/var/lib/postgresql".into(),
            ready: "pg_isready -h 127.0.0.1".into(),
            ..Service::default()
        };
        assert_eq!(postgres.check(), Ok(()));
        for image in [
            "redis:8-alpine",
            "pgvector/pgvector:pg18",
            "ghcr.io/a/b:1.2",
            "localhost:5000/x",
            "postgres@sha256:0123",
        ] {
            assert!(image_name(image), "{image}");
        }
        for image in ["", "-v", "a b", "a:", "a//b", "../x", "--privileged", "a$b"] {
            assert!(!image_name(image), "{image}");
        }
        for data in ["data", "/", "/a/../b", "/a,readonly", "/a b", "/a/"] {
            let one = Service {
                data: data.into(),
                ..postgres.clone()
            };
            assert!(one.check().is_err(), "{data}");
        }
        let path = Service {
            env: [("PATH".to_string(), "/x".to_string())].into(),
            ..postgres.clone()
        };
        assert!(path.check().is_err());

        // Other limits leave it the one it is; another password does not.
        let limited = Service {
            limits: Limits {
                memory_mb: Some(512),
                cpus: None,
            },
            ..postgres.clone()
        };
        assert_eq!(limited.digest(), postgres.digest());
        let other = Service {
            env: [("POSTGRES_PASSWORD".to_string(), "b".to_string())].into(),
            ..postgres.clone()
        };
        assert_ne!(other.digest(), postgres.digest());
    }

    #[test]
    fn requests_from_before_still_read_and_still_look_the_same() {
        let image: Request =
            serde_json::from_str(r#"{"do":"image","app":"a","release":1}"#).unwrap();
        let plain = Request::Image {
            app: "a".into(),
            release: 1,
            from: None,
        };
        assert_eq!(image, plain);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"do": "image", "app": "a", "release": 1})
        );
        let run: Request = serde_json::from_str(
            r#"{"do":"run","app":"a","release":1,"command":"x","env":{},"limits":{}}"#,
        )
        .unwrap();
        assert!(matches!(run, Request::Run { port: None, .. }), "{run:?}");
        assert!(serde_json::to_value(&run).unwrap().get("port").is_none());
    }

    #[tokio::test]
    async fn an_images_log_and_files_come_on_their_way() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("worker.sock");
        let listener =
            tokio::net::UnixListener::bind(socket.with_file_name("webapps.sock")).unwrap();
        let sent: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
        let bytes = sent.clone();
        let worker = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut asked = String::new();
            tokio::io::AsyncBufReadExt::read_line(&mut BufReader::new(read), &mut asked)
                .await
                .unwrap();
            write
                .write_all(log_line("#1 one\n").as_bytes())
                .await
                .unwrap();
            write
                .write_all(data_line(&bytes[..40_000]).as_bytes())
                .await
                .unwrap();
            write
                .write_all(log_line("#2 two\n").as_bytes())
                .await
                .unwrap();
            write
                .write_all(data_line(&bytes[40_000..]).as_bytes())
                .await
                .unwrap();
            write
                .write_all(b"{\"ok\":true,\"success\":true}\n")
                .await
                .unwrap();
            serde_json::from_str::<Value>(&asked).unwrap()
        });
        std::fs::write(dir.path().join("build.log"), "before\n").unwrap();
        let from = ImageFrom {
            dockerfile: "FROM scratch\n".into(),
            output: ImageOutput::Files,
            variables: BTreeMap::from([("A".to_string(), "1".to_string())]),
            ..ImageFrom::default()
        };
        let files = dir.path().join("pages.tar");
        let answer = Client::new(&socket)
            .image_from("a", 1, dir.path(), from, Some(&files))
            .await
            .unwrap();
        assert_eq!(answer["success"], true);
        let log = std::fs::read_to_string(dir.path().join("build.log")).unwrap();
        assert_eq!(log, "before\n#1 one\n#2 two\n");
        assert_eq!(std::fs::read(&files).unwrap(), sent);
        let asked = worker.await.unwrap();
        assert_eq!(asked["from"]["output"], "files");
        assert_eq!(asked["from"]["variables"]["A"], "1");
    }

    #[test]
    fn an_image_is_waited_for_as_long_as_a_build() {
        let image = |from| Request::Image {
            app: "a".into(),
            release: 1,
            from,
        };
        assert_eq!(
            answer_within(&image(None)),
            BUILD_TIMEOUT + Duration::from_secs(60)
        );
        // Another build may run before it.
        let text = image(Some(Box::default()));
        assert!(answer_within(&text) > BUILD_TIMEOUT * 2);
        assert_eq!(answer_within(&Request::List), Duration::from_secs(90));
    }

    #[tokio::test]
    async fn what_docker_says_is_added_to_the_release_s_log() {
        let dir = tempfile::tempdir().unwrap();
        let client = Client::new(&dir.path().join("worker.sock"));
        let listener = tokio::net::UnixListener::bind(&client.socket).unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let said = [
                    log_line("\n== RAST: build ==\n#1 FROM n8n\n"),
                    log_line("#2 \u{2713} done \"ok\"\n"),
                    "{\"ok\":true,\"success\":true,\"error\":\"\"}\n".to_string(),
                ];
                let _ = stream.write_all(said.concat().as_bytes()).await;
            }
        });
        let app = "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f";
        let log = dir.path().join("build.log");
        std::fs::write(&log, "template n8n\n").unwrap();
        let built = client.image(app, 1, dir.path()).await.unwrap();
        assert_eq!(built["success"], true);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "template n8n\n\n== RAST: build ==\n#1 FROM n8n\n#2 \u{2713} done \"ok\"\n"
        );
        // A link in the log's place is not followed, and nothing is built.
        let away = dir.path().join("away");
        std::fs::rename(&log, &away).unwrap();
        std::os::unix::fs::symlink(&away, &log).unwrap();
        let before = std::fs::read_to_string(&away).unwrap();
        assert!(client.image(app, 1, dir.path()).await.is_err());
        assert_eq!(std::fs::read_to_string(&away).unwrap(), before);
    }

    #[test]
    fn apps_are_project_ids_only() {
        assert!(valid_app("3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f"));
        for bad in [
            "",
            "..",
            "site",
            "3F2B8C1E-9A44-4C55-8F0E-0A1B2C3D4E5F",
            "3f2b8c1e9a444c558f0e0a1b2c3d4e5f",
            "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f/..",
        ] {
            assert!(!valid_app(bad), "{bad}");
        }
    }

    #[test]
    fn a_build_without_tests_reads_as_before() {
        let build = |tests| Request::Build {
            app: "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f".into(),
            release: 2,
            command: "npm test".into(),
            env: BTreeMap::new(),
            limits: Limits::NONE,
            tests,
            image: String::new(),
        };
        // A worker from before tests were asked for still takes a build.
        let plain = serde_json::to_value(build(false)).unwrap();
        assert!(plain.get("tests").is_none(), "{plain}");
        assert!(plain.get("image").is_none(), "{plain}");
        let tests = serde_json::to_value(build(true)).unwrap();
        assert_eq!(tests["tests"], true);
        let back: Request = serde_json::from_value(plain).unwrap();
        assert_eq!(back, build(false));
    }

    #[test]
    fn variables_rast_or_docker_read_are_refused() {
        for good in ["DATABASE_URL", "_x", "NODE_ENV", "APP_KEY2"] {
            assert!(valid_env_name(good), "{good}");
        }
        for bad in [
            "",
            "2A",
            "A-B",
            "A=B",
            "A B",
            "PATH",
            "PORT",
            "HOME",
            "DOCKER_HOST",
            "LD_PRELOAD",
            "RAST_X",
        ] {
            assert!(!valid_env_name(bad), "{bad}");
        }
        let env = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
        assert!(check_env(&env("A", "line one\nline two")).is_ok());
        assert!(check_env(&env("A", "x\0y")).is_err());
        assert!(check_env(&env("A", &"x".repeat(MAX_ENV_BYTES))).is_err());
    }
}

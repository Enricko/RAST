//! Web Apps' containers: what the web server asks of the Docker worker
//! ([`crate::worker`], `webapps.rs`) over `<run dir>/webapps.sock`, one JSON
//! line each way, and the web server's client. Before its answer to
//! [`Request::Image`] the worker sends what Docker says, in lines of its own
//! ([`log_line`]): RAST adds them to the release's build log, as the worker
//! may only read the releases.
//!
//! The worker trusts nothing it is sent as a path: an app is its project's
//! id, a release its number, and their folders are
//! `<data_dir>/webapps/<app>/releases/<number>`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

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
const MAX_ANSWER: usize = 1024 * 1024;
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
/// How long a command before going live may run.
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);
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
    },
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
    },
    /// Make the release's image from the Dockerfile in its folder:
    /// [`log_line`]s with what Docker says, then `{success, error}`.
    Image { app: String, release: u32 },
    /// Remove the images made for one release, or for every one of the app.
    DropImages {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release: Option<u32>,
    },
    /// Fetch a public repository's branch into the release: its files to
    /// the release's `source` folder, its commit to `source.commit`, and
    /// what Git says to the build log: `{success, error}`.
    Git {
        app: String,
        release: u32,
        url: String,
        branch: String,
    },
    /// What the release printed last: `{lines}`.
    Logs {
        app: String,
        release: u32,
        lines: u32,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub app: String,
    pub release: u32,
    pub running: bool,
    #[serde(default)]
    pub port: Option<u16>,
}

/// How long RAST waits for the worker's answer: a little longer than the
/// worker lets the request run. An image is built from a Dockerfile, which
/// downloads its base image first, as long as a build may take.
fn answer_within(request: &Request) -> Duration {
    match request {
        Request::Build { .. } | Request::Image { .. } => BUILD_TIMEOUT + Duration::from_secs(60),
        Request::Exec { .. } | Request::Git { .. } => EXEC_TIMEOUT + Duration::from_secs(60),
        _ => Duration::from_secs(90),
    }
}

/// A part of a build's log, on its way from the worker to RAST.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogPart {
    log: String,
}

/// The line that carries `text` to the release's build log.
pub fn log_line(text: &str) -> String {
    let mut line = json!({ "log": text }).to_string();
    line.push('\n');
    line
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
        self.ask(request, None).await
    }

    /// Make the release's image ([`Request::Image`]); what Docker says is
    /// added to the build log in `folder`, the release's, as it comes.
    pub async fn image(&self, app: &str, release: u32, folder: &Path) -> Result<Value, Refused> {
        let request = Request::Image {
            app: app.to_string(),
            release,
        };
        self.ask(&request, Some(&folder.join("build.log"))).await
    }

    async fn ask(&self, request: &Request, log: Option<&Path>) -> Result<Value, Refused> {
        match tokio::time::timeout(answer_within(request), self.exchange(request, log)).await {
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

    async fn exchange(&self, request: &Request, log: Option<&Path>) -> Result<Value, Refused> {
        let mut log = match log {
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
        loop {
            let line = read_line_capped(&mut reader, MAX_ANSWER)
                .await
                .map_err(lost)?
                .unwrap_or_default();
            let Ok(part) = serde_json::from_slice::<LogPart>(&line) else {
                return parse_answer(&String::from_utf8_lossy(&line));
            };
            // A full disk ends the log, not the build.
            if let Some(file) = &mut log {
                let written = async {
                    file.write_all(part.log.as_bytes()).await?;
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
    fn an_image_is_waited_for_as_long_as_a_build() {
        let image = Request::Image {
            app: "a".into(),
            release: 1,
        };
        assert_eq!(
            answer_within(&image),
            BUILD_TIMEOUT + Duration::from_secs(60)
        );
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

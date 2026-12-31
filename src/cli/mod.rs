//! RAST's command line in a workspace: `rast docker ls`, `rast files find`.
//!
//! VS Code's terminal, and the AI programs that work in one, run in a
//! container that sees the account's files and nothing else of RAST
//! ([`crate::codeserver`]). There `rast` (a few lines of shell, `rast.sh`)
//! passes what was typed to a socket of that workspace alone. This side
//! knows by the socket whose workspace it is, turns the words into a request
//! ([`table`]), decides whether it runs, is asked about or stays closed
//! ([`gate`], [`asks`]), and makes it through RAST's own router as the
//! account: every check a browser's request meets holds here as well.
//!
//! A program there has no session, no token and no way to answer its own
//! question. An app package brings its commands in `rast-cli.json` beside
//! its other files (docs/CLI.md).
//!
//! Commands rather than a tool protocol: an AI program reads about an app
//! when it needs it (`rast docker`), not about all of them in every request.

pub mod asks;
pub mod gate;
pub mod hand;
pub mod show;
pub mod table;

use std::{
    collections::HashMap,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Extension, Router,
};
use serde_json::{json, Value};
use tokio::{
    net::UnixListener,
    sync::{watch, Semaphore},
};
use tower::ServiceExt;

use crate::{
    api::desktop_requests::Ask,
    apphost::App,
    audit::AuditLog,
    auth::{AuthUser, ClientIp},
    codeserver::{workspaces, Program},
    state::AppState,
};
use asks::{Asks, Question, Verdict};
use gate::Level;
use table::{Call, Command, Place, Show, Table};

/// The event the account's pages hear when its questions changed.
pub const EVENT: &str = "cli.ask";
/// Where the workspace has its socket's folder, and the command.
pub const MOUNT: &str = "/run/rast-cli";
pub const COMMAND: &str = "/usr/local/bin/rast";
/// In that folder.
const SOCKET: &str = "rast.sock";
const SCRIPT: &str = "rast";
const CLIENT: &str = include_str!("rast.sh");
/// An app package's commands, in its version folder.
pub const PACKAGE_FILE: &str = "rast-cli.json";
const PACKAGE_FILE_MAX: u64 = 64 * 1024;

/// What is typed and piped in, at most.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// The largest answer that is read.
const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// How long a request, or a job a command started, may take.
const PATIENCE: Duration = Duration::from_secs(100);
/// Commands of one workspace at the same time.
const AT_ONCE: usize = 16;

/// RAST's own commands.
fn built_in() -> &'static [Table] {
    static TABLES: OnceLock<Vec<Table>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let tables: Vec<Table> = serde_json::from_str(include_str!("commands.json"))
            .unwrap_or_else(|error| {
                tracing::error!(%error, "RAST's own commands cannot be read");
                Vec::new()
            });
        tables
    })
}

/// A workspace's socket while RAST listens on it.
struct Listening {
    /// The socket's inode: a folder that was made anew needs a new one.
    inode: u64,
    _stop: watch::Sender<()>,
}

type PackageTable = (String, Option<Arc<Table>>);

/// What the command line keeps while RAST runs.
#[derive(Default)]
pub struct Cli {
    pub asks: Asks,
    /// RAST's API for a request that is somebody's already.
    router: OnceLock<Router>,
    open: Mutex<HashMap<(&'static str, i64), Listening>>,
    /// By app id, for its version.
    packages: Mutex<HashMap<String, PackageTable>>,
    /// By account: who used its desktop last, and on which page.
    hands: Mutex<HashMap<i64, LastHand>>,
}

struct LastHand {
    name: String,
    page: Option<String>,
    /// The person pressed Stop.
    stopped: Option<std::time::Instant>,
}

/// The workspace a socket belongs to.
#[derive(Clone, Copy)]
struct Here {
    program: &'static Program,
    owner: i64,
}

/// What a command prints, and how it ended.
struct Said {
    status: StatusCode,
    text: String,
}

impl Said {
    fn done(text: impl Into<String>) -> Self {
        Self {
            status: StatusCode::OK,
            text: text.into(),
        }
    }
    fn no(status: StatusCode, text: impl AsRef<str>) -> Self {
        Self {
            status,
            text: format!("rast: {}\n", text.as_ref().trim_end()),
        }
    }
    fn wrong(text: impl AsRef<str>) -> Self {
        Self::no(StatusCode::BAD_REQUEST, text)
    }
    fn refused(text: impl AsRef<str>) -> Self {
        Self::no(StatusCode::FORBIDDEN, text)
    }
    fn failed(text: impl AsRef<str>) -> Self {
        Self::no(StatusCode::UNPROCESSABLE_ENTITY, text)
    }
}

impl IntoResponse for Said {
    fn into_response(self) -> Response {
        (
            self.status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            self.text,
        )
            .into_response()
    }
}

/// A workspace's folder for the command line, on the server.
pub fn folder(data_dir: &Path, program: &Program, owner: i64) -> PathBuf {
    data_dir
        .join("cli")
        .join(program.id)
        .join(owner.to_string())
}

/// What a workspace mounts, read-only: the folder with the socket, and the
/// command. None when RAST made neither (an older one).
pub fn mounts(
    data_dir: &Path,
    program: &Program,
    owner: i64,
) -> Option<[(PathBuf, &'static str); 2]> {
    let folder = folder(data_dir, program, owner);
    let script = folder.join(SCRIPT);
    let real = |path: &Path, dir: bool| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| if dir { meta.is_dir() } else { meta.is_file() })
    };
    (program.has_cli()
        && real(&folder, true)
        && real(&script, false)
        && !folder.to_string_lossy().contains(','))
    .then_some([(folder, MOUNT), (script, COMMAND)])
}

impl Cli {
    /// The router requests go through; without it (tests of other parts) no
    /// socket opens.
    pub fn attach(&self, router: Router) {
        let _ = self.router.set(router);
    }

    fn listening(&self) -> MutexGuard<'_, HashMap<(&'static str, i64), Listening>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Listen for an account's workspace: before it starts, and after RAST
    /// itself did.
    pub fn listen(&self, state: &AppState, program: &'static Program, owner: i64) {
        if !program.has_cli() || self.router.get().is_none() {
            return;
        }
        if let Err(error) = self.try_listen(state, program, owner) {
            tracing::warn!(user = owner, program = program.name, %error, "the command line of a workspace is off");
        }
    }

    fn try_listen(
        &self,
        state: &AppState,
        program: &'static Program,
        owner: i64,
    ) -> std::io::Result<()> {
        let folder = folder(&state.config.data_dir, program, owner);
        let socket = folder.join(SOCKET);
        let mut open = self.listening();
        let inode = std::fs::symlink_metadata(&socket).map(|meta| meta.ino());
        if let (Some(listening), Ok(inode)) = (open.get(&(program.id, owner)), &inode) {
            if listening.inode == *inode {
                return Ok(());
            }
        }
        std::fs::create_dir_all(&folder)?;
        // RAST and its worker (of the same group); nobody else on the server.
        let above = folder.ancestors().take(3);
        for dir in above {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
        }
        // Written over rather than replaced: a workspace that runs has this
        // very file mounted.
        let script = folder.join(SCRIPT);
        if std::fs::read(&script).ok().as_deref() != Some(CLIENT.as_bytes()) {
            std::fs::write(&script, CLIENT)?;
        }
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        if inode.is_ok() {
            std::fs::remove_file(&socket)?;
        }
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
        let inode = std::fs::symlink_metadata(&socket)?.ino();
        let (stop, mut stopped) = watch::channel(());
        let mut ending = state.events.shutdown_receiver();
        let router = Router::new()
            .route("/run", post(run))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .layer(Extension(Here { program, owner }))
            .layer(Extension(Arc::new(Semaphore::new(AT_ONCE))))
            .with_state(state.clone());
        tokio::spawn(async move {
            let end = async move {
                tokio::select! {
                    _ = stopped.changed() => {}
                    _ = ending.wait_for(|over| *over) => {}
                }
            };
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(end)
                .await;
        });
        open.insert((program.id, owner), Listening { inode, _stop: stop });
        Ok(())
    }

    /// The program's workspaces that run now: these are listened for, others
    /// no longer.
    pub fn keep(&self, state: &AppState, program: &'static Program, running: &[i64]) {
        if !program.has_cli() {
            return;
        }
        for owner in running {
            self.listen(state, program, *owner);
        }
    }

    /// A workspace stopped, or its account may no longer use it.
    pub fn close(&self, state: &AppState, program: &'static Program, owner: i64) {
        if self.listening().remove(&(program.id, owner)).is_some() {
            let _ =
                std::fs::remove_file(folder(&state.config.data_dir, program, owner).join(SOCKET));
        }
        self.asks.forget(owner);
    }

    /// The person takes everything back: nothing is allowed for a while any
    /// more, and nobody touches the desktop for a moment.
    pub fn stop(&self, owner: i64) {
        self.asks.forget(owner);
        let mut hands = self.hands.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hand) = hands.get_mut(&owner) {
            hand.stopped = Some(std::time::Instant::now());
        }
    }

    fn stopped(&self, owner: i64) -> bool {
        let hands = self.hands.lock().unwrap_or_else(|e| e.into_inner());
        let at = hands.get(&owner).and_then(|hand| hand.stopped);
        at.is_some_and(|at| at.elapsed() < hand::STOPPED)
    }

    /// Who uses the account's desktop, as its questions name them.
    fn hand_of(&self, owner: i64) -> String {
        let hands = self.hands.lock().unwrap_or_else(|e| e.into_inner());
        hands
            .get(&owner)
            .map_or_else(|| "RAST".to_string(), |hand| hand.name.clone())
    }

    /// An installed app's commands, read once for each version.
    fn of_package(&self, app: &App) -> Option<Arc<Table>> {
        let version = format!("{}/{}", app.version, app.revision);
        let mut packages = self.packages.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((known, table)) = packages.get(&app.app_id) {
            if *known == version {
                return table.clone();
            }
        }
        let table = read_package(app).unwrap_or_else(|error| {
            tracing::warn!(app = %app.app_id, %error, "an app's commands cannot be used");
            None
        });
        packages.insert(app.app_id.clone(), (version, table.clone()));
        table
    }
}

fn read_package(app: &App) -> Result<Option<Arc<Table>>, String> {
    let path = app.root.join(PACKAGE_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() > PACKAGE_FILE_MAX {
        return Err(format!("{PACKAGE_FILE} is no file of at most 64 KiB"));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let table = Table::of_package(&text, app.api_prefix())?;
    if table.name == "help"
        || table.name == "api"
        || table.name == "whoami"
        || table.name == "window"
        || table.name == "desktop"
        || built_in().iter().any(|own| own.name == table.name)
    {
        return Err(format!("`{}` is RAST's own word", table.name));
    }
    Ok(Some(Arc::new(table)))
}

/// `<cwd> 0 <count> 0 <word> 0 … <what was piped in>`, as `rast.sh` sends it.
fn typed(body: &[u8]) -> Option<(String, Vec<String>, Option<Vec<u8>>)> {
    let mut rest = body;
    let mut next = || {
        let end = rest.iter().position(|b| *b == 0)?;
        let word = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        Some(word)
    };
    let cwd = next()?;
    let count: usize = next()?.parse().ok().filter(|count| *count <= 2000)?;
    let mut words = Vec::new();
    for _ in 0..count {
        words.push(next()?);
    }
    let input = words.iter().any(|word| word == "-").then(|| rest.to_vec());
    Some((cwd, words, input))
}

async fn run(
    State(state): State<AppState>,
    Extension(here): Extension<Here>,
    Extension(room): Extension<Arc<Semaphore>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(_room) = room.try_acquire() else {
        return Said::no(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many commands run in this workspace at once",
        )
        .into_response();
    };
    let Some((cwd, words, input)) = typed(&body) else {
        return Said::wrong("this is no command").into_response();
    };
    let user = match speaker(&state, here).await {
        Ok(user) => user,
        Err(said) => return said.into_response(),
    };
    let one = One {
        state: &state,
        here,
        place: Place {
            home: format!("/home/{}", user.username.to_ascii_lowercase()),
            cwd,
            input,
        },
        user,
        typed: words.clone(),
        raw: false,
        agent: hand::agent(&headers),
    };
    one.run(words).await.into_response()
}

/// The account whose workspace it is, while a browser's session of it could
/// do the same.
async fn speaker(state: &AppState, here: Here) -> Result<AuthUser, Said> {
    let unsure = |error| {
        tracing::warn!(user = here.owner, %error, "a workspace's command got no account");
        Said::failed("RAST cannot tell whose workspace this is right now")
    };
    let user = workspaces::account(state, here.owner)
        .await
        .map_err(unsure)?
        .ok_or_else(|| Said::refused("this account is gone or turned off"))?;
    if !workspaces::may_use(state, here.program, here.owner)
        .await
        .map_err(unsure)?
    {
        return Err(Said::refused(format!(
            "this account may no longer use {}",
            here.program.name
        )));
    }
    if user.must_change_password {
        return Err(Said::refused(
            "RAST waits for a new password; sign in there first",
        ));
    }
    if crate::auth::totp::enrollment_pending(&state.db, user.role, user.id)
        .await
        .map_err(unsure)?
    {
        return Err(Said::refused(
            "RAST waits for two-factor authentication to be set up; sign in there first",
        ));
    }
    // Somebody with less than the account has may type in this terminal, and
    // the words do not say who typed them.
    if crate::auth::visit::limited_inside(user.id) {
        return Err(Said::refused(
            "somebody visits this desktop with less than the account has; RAST's commands rest until they left",
        ));
    }
    Ok(user)
}

/// One command on its way.
struct One<'a> {
    state: &'a AppState,
    here: Here,
    user: AuthUser,
    place: Place,
    typed: Vec<String>,
    /// `--json`: the answer as it is.
    raw: bool,
    /// The AI program that typed it, if it says so.
    agent: Option<&'static str>,
}

/// What is about to be done, for the question and the log.
struct Deed {
    level: Level,
    /// The kind that can be allowed for a while.
    kind: Option<String>,
    /// What it means, where the command does not say it.
    about: Option<&'static str>,
}

impl One<'_> {
    async fn run(mut self, mut words: Vec<String>) -> Said {
        let end = words
            .iter()
            .position(|word| word == "--")
            .unwrap_or(words.len());
        let mut help = false;
        let mut at = 0;
        words.retain(|word| {
            at += 1;
            let ours = at <= end;
            match word.as_str() {
                "--json" if ours => {
                    self.raw = true;
                    false
                }
                "--help" | "-h" if ours => {
                    help = true;
                    false
                }
                _ => true,
            }
        });
        let Some(first) = words.first().map(String::as_str) else {
            return self.overview().await;
        };
        match first {
            "help" => match words.get(1).cloned() {
                None => self.overview().await,
                Some(app) => self.help(&app).await,
            },
            "whoami" => Said::done(format!(
                "{} ({}), in {}\n",
                self.user.username,
                self.user.role.as_str(),
                self.here.program.name
            )),
            "api" if help => Said::done(API_HELP),
            "api" => self.api(&words[1..]).await,
            "desktop" if help => Said::done(hand::HELP),
            "desktop" => self.desktop(&words[1..]).await,
            "window" if help => Said::done(WINDOW_HELP),
            "window" => self.window(&words[1..]).await,
            app => {
                let app = app.to_string();
                let Some((table, id)) = self.table(&app).await else {
                    return Said::wrong(format!(
                        "there is no `{app}` here; `rast` lists what there is"
                    ));
                };
                let Some(name) = words.get(1).filter(|_| !help) else {
                    return Said::done(table.help());
                };
                let Some(command) = table.command(name) else {
                    return Said::wrong(format!(
                        "`{app}` has no `{name}`.\n{}",
                        table.help().trim_end()
                    ));
                };
                self.command(&table, id.as_deref(), command, &words[2..])
                    .await
            }
        }
    }

    /// The commands under a word, and the app package they come from.
    async fn table(&self, name: &str) -> Option<(Arc<Table>, Option<String>)> {
        if let Some(own) = built_in().iter().find(|table| table.name == name) {
            return Some((Arc::new(own.clone()), None));
        }
        for app in self.state.apps.list() {
            if let Some(table) = self.state.cli.of_package(&app).filter(|t| t.name == name) {
                return self
                    .may_open(&app.app_id)
                    .await
                    .then(|| (table, Some(app.app_id.clone())));
            }
        }
        None
    }

    async fn may_open(&self, app: &str) -> bool {
        crate::access::app_installed(&self.state.db, app).await
            && crate::access::app_access(&self.state.db, &self.user, app)
                .await
                .is_ok_and(|access| access.allowed)
    }

    async fn overview(&self) -> Said {
        let mut text = String::from(
            "RAST's command line. `rast <app>` lists an app's commands, --json gives the whole answer.\n\n",
        );
        for table in built_in() {
            let open = match &table.app {
                Some(app) => self.may_open(app).await,
                None => true,
            };
            if open {
                text.push_str(&format!("{}\t{}\n", table.name, table.about));
            }
        }
        let mut others = Vec::new();
        for app in self.state.apps.list() {
            if !self.may_open(&app.app_id).await {
                continue;
            }
            match self.state.cli.of_package(&app) {
                Some(table) => text.push_str(&format!("{}\t{}\n", table.name, table.about)),
                None => others.push(app.app_id.clone()),
            }
        }
        text.push_str("desktop\tThe person's desktop: open and close apps, look, click, type\n");
        text.push_str("api\tAny other request to RAST's API (rast api --help)\n");
        if !others.is_empty() {
            others.sort();
            text.push_str(&format!(
                "window\tAsk an app's open window (rast window --help): {}\n",
                others.join(", ")
            ));
        }
        text.push_str(
            "\nWhat changes something waits until the person allows it on their desktop.\n",
        );
        Said::done(text)
    }

    async fn help(&self, app: &str) -> Said {
        match app {
            "api" => Said::done(API_HELP),
            "desktop" => Said::done(hand::HELP),
            "window" => Said::done(WINDOW_HELP),
            app => match self.table(app).await {
                Some((table, _)) => Said::done(table.help()),
                None => Said::wrong(format!("there is no `{app}` here")),
            },
        }
    }

    async fn command(
        &self,
        table: &Table,
        app: Option<&str>,
        command: &Command,
        typed: &[String],
    ) -> Said {
        let values = match command.values(typed, &self.place) {
            Ok(values) => values,
            Err(fault) => {
                return Said::wrong(format!(
                    "{fault}\nusage: rast {} {} {}",
                    table.name, command.name, command.args
                ))
            }
        };
        let kind = Some(format!("{} {}", table.name, command.name));
        if let Some(method) = &command.window {
            let Some(app) = app else {
                return Said::failed("this command belongs to no window");
            };
            let level = if command.reads {
                Level::Free
            } else {
                Level::Ask
            };
            return self
                .ask_window(
                    app,
                    method,
                    Value::Object(values),
                    Deed {
                        level,
                        kind,
                        about: None,
                    },
                    &command.show,
                )
                .await;
        }
        let call = match command.call(values) {
            Ok(call) => call,
            Err(fault) => return Said::wrong(fault),
        };
        let mut level = self.level(&call);
        // An app knows of its own requests which of them change nothing.
        if command.reads && app.is_some() && !matches!(level, Level::Never(_)) {
            level = Level::Free;
        }
        let kind = kind.filter(|_| level == Level::Ask);
        self.request(
            call,
            Deed {
                level,
                kind,
                about: None,
            },
            &command.show,
            command.job,
        )
        .await
    }

    fn level(&self, call: &Call) -> Level {
        match Method::from_bytes(call.method.as_bytes()) {
            Ok(method) => gate::decide(&method, &call.path, &call.query, call.body.as_ref()),
            Err(_) => Level::Never("this is no request"),
        }
    }

    /// `rast api GET /api/monitor/snapshot`, `rast api POST /api/x '{…}'`.
    async fn api(&self, words: &[String]) -> Said {
        let [method, address, rest @ ..] = words else {
            return Said::wrong(API_HELP.trim_end());
        };
        let method = method.to_ascii_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
            return Said::wrong(format!("`{method}` is no request"));
        }
        let (path, query) = address.split_once('?').unwrap_or((address, ""));
        let query = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let body = match rest {
            [] => None,
            [text] => {
                let piped = (text == "-").then(|| self.place.input.clone().unwrap_or_default());
                let text = piped.unwrap_or_else(|| text.clone().into_bytes());
                match serde_json::from_slice::<Value>(&text) {
                    Ok(body) => Some(body),
                    Err(error) => return Said::wrong(format!("this is no JSON: {error}")),
                }
            }
            _ => return Said::wrong(API_HELP.trim_end()),
        };
        let call = Call {
            method,
            path: path.to_string(),
            query,
            body,
        };
        let level = self.level(&call);
        self.request(
            call,
            Deed {
                level,
                kind: None,
                about: None,
            },
            &Show::default(),
            false,
        )
        .await
    }

    /// `rast window wordcraft ui.state '{…}'`.
    async fn window(&self, words: &[String]) -> Said {
        let (app, method, params) = match words {
            [app, method] => (app, method, json!({})),
            [app, method, params] => {
                let piped = (params == "-").then(|| self.place.input.clone().unwrap_or_default());
                let params = piped.unwrap_or_else(|| params.clone().into_bytes());
                match serde_json::from_slice::<Value>(&params) {
                    Ok(params) if params.is_object() => (app, method, params),
                    _ => return Said::wrong("what a window is asked with is a JSON object"),
                }
            }
            _ => return Said::wrong(WINDOW_HELP.trim_end()),
        };
        if !crate::api::desktop_requests::method_name(method) {
            return Said::wrong(format!("`{method}` is no method of a window"));
        }
        if self.state.apps.get(app).is_none() || !self.may_open(app).await {
            return Said::wrong(format!("there is no app `{app}` here"));
        }
        let deed = Deed {
            level: Level::Ask,
            kind: Some(hand::KIND.to_string()),
            about: Some(hand::ABOUT),
        };
        self.ask_window(app, method, params, deed, &Show::default())
            .await
    }

    /// `rast desktop click 12`: done on the person's page, in their sight.
    async fn desktop(&self, words: &[String]) -> Said {
        let act = match hand::read(words, &self.place) {
            Ok(Some(act)) => act,
            Ok(None) => return Said::done(hand::HELP),
            Err(why) => return Said::wrong(why),
        };
        if self.state.cli.stopped(self.user.id) {
            return Said::refused(
                "the person pressed Stop on their desktop; ask them before you go on",
            );
        }
        let mut deed = Deed {
            level: act.level,
            kind: Some(hand::KIND.to_string()),
            about: Some(match act.level {
                Level::Each => hand::GUARDED,
                _ => hand::ABOUT,
            }),
        };
        if let Err(said) = self.allowed(&deed).await {
            return said;
        }
        let mut answer = self.by_hand(&act, act.level == Level::Each).await;
        if answer["code"] == "guarded" {
            deed = Deed {
                level: Level::Each,
                kind: None,
                about: Some(hand::GUARDED),
            };
            if let Err(said) = self.allowed(&deed).await {
                return said;
            }
            answer = self.by_hand(&act, true).await;
        }
        let said = if answer["ok"] != true {
            let why = answer["error"]
                .as_str()
                .unwrap_or("the desktop gave no answer");
            let why = hand::printable(why);
            match answer["code"].as_str() {
                Some("no_page") => Said::failed(
                    "the person's RAST desktop is not open in a browser; \
                     `rast files`, `rast docker` and the like work without it",
                ),
                Some("closed" | "stopped") => Said::refused(why),
                _ => Said::failed(why),
            }
        } else if self.raw {
            Said::done(show::cut(answer["result"].to_string()))
        } else {
            let text = answer["result"]["text"].as_str().unwrap_or_default();
            Said::done(show::cut(format!("{}\n", hand::printable(text).trim_end())))
        };
        self.log(&deed, said.status == StatusCode::OK).await;
        said
    }

    /// On the page where the last one was done, while that is open and seen:
    /// the numbers of a look are that page's.
    async fn by_hand(&self, act: &hand::Act, guarded: bool) -> Value {
        let name = self.from();
        let last = {
            let mut hands = self
                .state
                .cli
                .hands
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let hand = hands.entry(self.user.id).or_insert(LastHand {
                name: String::new(),
                page: None,
                stopped: None,
            });
            hand.name.clone_from(&name);
            hand.page.clone()
        };
        let mut params = act.params.clone();
        params["guarded"] = guarded.into();
        let ask = |page: Option<String>, mut params: Value| {
            params["named"] = page.is_some().into();
            self.state.desk.ask(
                &self.state.events,
                self.user.id,
                Ask {
                    app: hand::APP.into(),
                    method: act.method.into(),
                    params,
                    page,
                    window: None,
                    wait: PATIENCE,
                    hand: Some(self.agent.unwrap_or(self.here.program.name).to_string()),
                },
            )
        };
        let mut answer = json!({"ok": false, "code": "page_gone"});
        if last.is_some() {
            answer = ask(last, params.clone()).await;
        }
        if matches!(answer["code"].as_str(), Some("page_gone" | "hidden")) {
            answer = ask(None, params).await;
        }
        let mut hands = self
            .state
            .cli
            .hands
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hand) = hands.get_mut(&self.user.id) {
            hand.page = answer["page"].as_str().map(String::from);
        }
        answer
    }

    /// Who asks, as the person's cards name them.
    fn from(&self) -> String {
        match self.agent {
            Some(agent) => format!("{agent} in {}", self.here.program.name),
            None => self.here.program.name.to_string(),
        }
    }

    async fn ask_window(
        &self,
        app: &str,
        method: &str,
        params: Value,
        deed: Deed,
        show: &Show,
    ) -> Said {
        if let Err(said) = self.allowed(&deed).await {
            return said;
        }
        let answer = self
            .state
            .desk
            .ask(
                &self.state.events,
                self.user.id,
                Ask {
                    app: app.to_string(),
                    method: method.to_string(),
                    params,
                    page: None,
                    window: None,
                    wait: PATIENCE,
                    hand: Some(self.agent.unwrap_or(self.here.program.name).to_string()),
                },
            )
            .await;
        let said = if answer["ok"] == true {
            self.shown(show, &answer["result"])
        } else {
            Said::failed(
                answer["error"]
                    .as_str()
                    .unwrap_or("the window gave no answer"),
            )
        };
        self.log(&deed, said.status == StatusCode::OK).await;
        said
    }

    fn shown(&self, how: &Show, answer: &Value) -> Said {
        Said::done(if self.raw {
            show::cut(answer.to_string())
        } else {
            show::show(how, answer)
        })
    }

    /// The person's word, where it takes one.
    async fn allowed(&self, deed: &Deed) -> Result<(), Said> {
        match deed.level {
            Level::Free => return Ok(()),
            Level::Never(why) => return Err(Said::refused(format!("closed here: {why}"))),
            Level::Ask | Level::Each => {}
        }
        let kind = deed.kind.clone().filter(|_| deed.level == Level::Ask);
        let asks = &self.state.cli.asks;
        if kind
            .as_deref()
            .is_some_and(|kind| asks.allowed(self.user.id, kind))
        {
            return Ok(());
        }
        let question = Question {
            id: asks::id(
                self.user.id,
                deed.about
                    .filter(|_| deed.level == Level::Each)
                    .unwrap_or(self.here.program.id),
                &self.place.cwd,
                &self.typed,
                self.place.input.as_deref(),
            ),
            line: line(&self.typed),
            input: self.place.input.as_deref().map(preview),
            cwd: self.place.cwd.chars().take(300).collect(),
            from: self.from(),
            kind,
            about: deed.about.map(String::from),
        };
        let tell = |_: &Question| self.changed();
        let verdict = asks.ask(self.user.id, question, asks::WAIT, tell).await;
        match verdict {
            Verdict::Go => Ok(()),
            Verdict::Refused => {
                self.record(false, "refused by the person").await;
                Err(Said::refused("the person said no to this command"))
            }
            Verdict::Later => {
                let seen = self.state.desk.open_pages(self.user.id) > 0;
                Err(Said::no(
                    StatusCode::REQUEST_TIMEOUT,
                    if seen {
                        "waiting for the person to allow this on their RAST desktop. \
                         Run the same command again to go on waiting."
                    } else {
                        "this waits for the person's word, and their RAST desktop is closed. \
                         Once it is open, run the same command again."
                    },
                ))
            }
            Verdict::TooMany => Err(Said::refused(
                "too many commands wait for the person's word already",
            )),
        }
    }

    /// The account's pages look at the questions again.
    fn changed(&self) {
        self.state
            .events
            .publish_user(EVENT, self.user.id, json!({}));
    }

    async fn request(&self, call: Call, deed: Deed, show: &Show, job: bool) -> Said {
        if let Err(said) = self.allowed(&deed).await {
            return said;
        }
        let (status, answer) = match self.send(&call).await {
            Ok(answered) => answered,
            Err(fault) => {
                self.log(&deed, false).await;
                return Said::failed(fault);
            }
        };
        self.log(&deed, status.is_success()).await;
        let answer = match answer {
            Answer::Json(answer) => answer,
            Answer::Text(text) if status.is_success() => return Said::done(show::cut(text)),
            Answer::Text(_) => Value::Null,
            Answer::Bytes(count) => {
                return Said::failed(format!(
                    "the answer is a file of {count} bytes; use `rast files`"
                ))
            }
        };
        if !status.is_success() {
            let message = answer["error"]["message"]
                .as_str()
                .map_or_else(|| format!("RAST answered {status}"), String::from);
            return match status {
                StatusCode::FORBIDDEN => Said::refused(message),
                _ => Said::failed(message),
            };
        }
        if job && !self.raw {
            if let Some(id) = answer["jobId"].as_str() {
                return self.wait_for(id, show).await;
            }
        }
        self.shown(show, &answer)
    }

    /// A request through RAST's router, as the account.
    async fn send(&self, call: &Call) -> Result<(StatusCode, Answer), String> {
        let router = self.state.cli.router.get().ok_or("RAST is starting")?;
        let mut address = call.path.clone();
        if !call.query.is_empty() {
            let mut query = form_urlencoded::Serializer::new(String::new());
            query.extend_pairs(&call.query);
            address.push('?');
            address.push_str(&query.finish());
        }
        let mut request = Request::builder()
            .method(call.method.as_str())
            .uri(address)
            .header(header::HOST, "rast");
        let body = match &call.body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let mut request = request
            .body(body)
            .map_err(|_| "this is no address".to_string())?;
        request.extensions_mut().insert(self.user.clone());
        request
            .extensions_mut()
            .insert(ClientIp(std::net::Ipv4Addr::LOCALHOST.into()));
        let answering = async {
            let response = match router.clone().oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            };
            let status = response.status();
            let kind = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|kind| kind.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let bytes = axum::body::to_bytes(response.into_body(), MAX_ANSWER)
                .await
                .map_err(|_| "the answer is too long for the command line".to_string())?;
            let answer = if kind.starts_with("application/json") {
                Answer::Json(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
            } else {
                match String::from_utf8(bytes.to_vec()) {
                    Ok(text) => Answer::Text(text),
                    Err(_) => Answer::Bytes(bytes.len()),
                }
            };
            Ok((status, answer))
        };
        tokio::time::timeout(PATIENCE, answering)
            .await
            .map_err(|_| "RAST took too long to answer".to_string())?
    }

    /// A job's end, or word that it goes on.
    async fn wait_for(&self, id: &str, show: &Show) -> Said {
        let look = Call {
            method: "GET".into(),
            path: format!("/api/jobs/{id}"),
            query: Vec::new(),
            body: None,
        };
        let begun = tokio::time::Instant::now();
        loop {
            let job = match self.send(&look).await {
                Ok((status, Answer::Json(job))) if status.is_success() => job,
                Ok(_) => return Said::failed(format!("job {id} cannot be followed")),
                Err(fault) => return Said::failed(fault),
            };
            match job["status"].as_str().unwrap_or_default() {
                "done" => {
                    let result = job.get("result").filter(|result| !result.is_null());
                    return self.shown(show, result.unwrap_or(&json!({"done": true})));
                }
                "failed" | "cancelled" => {
                    let why = job["error"].as_str().or(job["message"].as_str());
                    return Said::failed(why.unwrap_or("the job did not finish"));
                }
                _ if begun.elapsed() >= PATIENCE => {
                    return Said::done(format!("it goes on; see: rast jobs show {id}\n"));
                }
                _ => tokio::time::sleep(Duration::from_millis(400)).await,
            }
        }
    }

    /// What the person was asked about is in Activity Logs.
    async fn log(&self, deed: &Deed, worked: bool) {
        if deed.level != Level::Free {
            self.record(worked, "").await;
        }
    }

    async fn record(&self, worked: bool, detail: &str) {
        crate::audit::record_with_events(
            &self.state.db,
            &self.state.events,
            AuditLog {
                user_id: Some(self.user.id),
                username: self.user.known_as(),
                action: "cli.run".into(),
                object_type: "command".into(),
                object_id: self.here.program.id.into(),
                object_path: line(&self.typed),
                result: if worked { "success" } else { "failure" }.into(),
                detail: detail.into(),
                ip: String::new(),
            },
        )
        .await;
    }
}

enum Answer {
    Json(Value),
    Text(String),
    Bytes(usize),
}

/// The words as somebody would type them, one line of at most 500 letters.
fn line(words: &[String]) -> String {
    let mut line = String::from("rast");
    for word in words {
        line.push(' ');
        let simple = !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_alphanumeric() || "-_./=:,@%+~".contains(c));
        if simple {
            line.push_str(word);
        } else {
            line.push('\'');
            // Nothing hides behind a line's end or a mark that turns text round.
            line.extend(word.replace('\'', "'\\''").chars().map(visible));
            line.push('\'');
        }
    }
    shorten(line, 500)
}

fn visible(c: char) -> char {
    match c {
        '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}'
        | '\u{feff}' => '\u{fffd}',
        c if c.is_control() => '\u{fffd}',
        c => c,
    }
}

fn shorten(text: String, most: usize) -> String {
    if text.chars().count() <= most {
        return text;
    }
    let left = text.chars().count() - most;
    let kept: String = text.chars().take(most).collect();
    format!("{kept}… ({left} more letters)")
}

fn preview(input: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(input)
        .chars()
        .map(|c| if c == '\n' { c } else { visible(c) })
        .collect();
    shorten(text, 1500)
}

const API_HELP: &str = "rast api <GET|POST|PUT|PATCH|DELETE> <path> [json|-]\n\
    Any request to RAST's API as this account, e.g. rast api GET '/api/jobs?perPage=5'\n\
    The person is asked about every change.\n";
const WINDOW_HELP: &str = "rast window <app> <method> [json|-]\n\
    Asks the app's window on the person's desktop, e.g. rast window wordcraft ui.inspect\n";

#[cfg(test)]
mod tests;

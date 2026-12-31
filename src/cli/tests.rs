//! The command line end to end: the script a workspace has, run by `sh`,
//! against RAST's real router.

use std::process::Stdio;

use axum::http::Method;
use serde_json::json;

use super::{table::args, *};
use crate::{
    access, api,
    auth::Role,
    cli::asks::Answer as Word,
    codeserver::CODE,
    config::{Config, FileConfig},
};

struct Rig {
    _policy: tokio::sync::RwLockReadGuard<'static, ()>,
    state: AppState,
    dir: tempfile::TempDir,
    boss: i64,
    /// The variable an AI program sets for what it runs.
    agent: Option<&'static str>,
}

struct Ended {
    code: i32,
    out: String,
    err: String,
}

impl Rig {
    async fn start() -> Self {
        let policy = access::POLICY_IN_TESTS.read().await;
        access::set_package_apps(
            [CODE.app_id, "jot", "thief", "files2"]
                .map(|id| access::PackageApp {
                    id: id.into(),
                    name: id.into(),
                    description: String::new(),
                    window_only: false,
                })
                .to_vec(),
        );
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                public_url: Some("https://rast.test".into()),
                packages_check_interval_minutes: Some(0),
                worker_socket: Some(dir.path().join("run/worker.sock")),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        // Ids of its own: visits and answers are kept by them, for every test
        // of the program.
        static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(77);
        let first = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) * 10_000;
        sqlx::query("INSERT INTO sqlite_sequence (name, seq) VALUES ('users', ?)")
            .bind(first)
            .execute(&state.db)
            .await
            .unwrap();
        let mut boss = 0;
        for (name, role) in [("boss", Role::Admin), ("alice", Role::User)] {
            let password = format!("Pw-{}-A1!", uuid::Uuid::new_v4().simple());
            let id =
                crate::users::create(&state.db, &state.config, name, &password, role, None, None)
                    .await
                    .unwrap()
                    .id;
            std::fs::create_dir_all(state.storage.home_dir(name)).unwrap();
            if role == Role::Admin {
                boss = id;
            }
        }
        let rig = Self {
            _policy: policy,
            state,
            dir,
            boss,
            agent: None,
        };
        rig.install(CODE.app_id, CODE.package_id, None);
        rig.state
            .cli
            .attach(api::router_for_accounts(rig.state.clone()));
        rig
    }

    fn install(&self, app: &str, package: &str, commands: Option<Value>) {
        let mut spec = json!({"id": app, "window": {"entry": "ui/app.js", "sdk": 1}});
        if commands.is_some() {
            spec["server"] = json!({
                "executable": "bin/x", "hostApi": 1,
                "apiPrefix": format!("/api/{app}"), "eventPrefix": format!("{app}.")
            });
        }
        let mut installed = App::for_tests_in_package(
            app,
            package,
            serde_json::from_value(spec).unwrap(),
            self.dir.path().join(app),
        );
        let root = self.dir.path().join(app);
        std::fs::create_dir_all(&root).unwrap();
        Arc::get_mut(&mut installed).unwrap().root = root;
        if let Some(commands) = commands {
            std::fs::write(installed.root.join(PACKAGE_FILE), commands.to_string()).unwrap();
        }
        self.state.apps.insert_for_tests(installed);
    }

    /// Type a command in the account's VS Code.
    async fn typed(&self, owner: i64, words: &[&str], input: Option<&str>) -> Ended {
        self.state.cli.listen(&self.state, &CODE, owner);
        let folder = folder(&self.state.config.data_dir, &CODE, owner);
        let script = std::fs::read_to_string(folder.join(SCRIPT)).unwrap();
        let here = script
            .replace(MOUNT, &folder.display().to_string())
            .replace("\"$PWD\"", "/home/boss/work");
        assert!(here.contains("/home/boss/work") && !here.contains(MOUNT));
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", &here, "rast"])
            .args(words)
            // (These tests may be run by one of them.)
            .env_remove("CLAUDECODE")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SANDBOX")
            .envs(self.agent.map(|name| (name, "1")))
            .current_dir(self.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.map(str::to_string);
        // Without input the pipe stays open, as an AI program leaves it: the
        // script must not wait for it.
        let held = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Some(input) = input {
                stdin.write_all(input.as_bytes()).await.unwrap();
                None
            } else {
                Some(stdin)
            }
        });
        let held = held.await.unwrap();
        let done = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
            .await
            .expect("the script ends")
            .unwrap();
        drop(held);
        Ended {
            code: done.status.code().unwrap(),
            out: String::from_utf8(done.stdout).unwrap(),
            err: String::from_utf8(done.stderr).unwrap(),
        }
    }

    async fn boss(&self, words: &[&str]) -> Ended {
        self.typed(self.boss, words, None).await
    }

    /// Type a command, and give this answer to its question.
    async fn answered(&self, words: &[&str], input: Option<&str>, word: Word) -> (Ended, Question) {
        let answering = async {
            for _ in 0..200 {
                if let Some(question) = self.state.cli.asks.open(self.boss).pop() {
                    assert!(self.state.cli.asks.answer(self.boss, &question.id, word));
                    return question;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("nobody was asked about {words:?}");
        };
        tokio::join!(self.typed(self.boss, words, input), answering)
    }

    fn home(&self) -> PathBuf {
        self.state.storage.home_dir("boss")
    }
}

#[tokio::test]
async fn reads_run_and_say_little() {
    let rig = Rig::start().await;
    std::fs::create_dir_all(rig.home().join("work")).unwrap();
    std::fs::write(rig.home().join("work/note.txt"), "first\n\tsecond\n").unwrap();

    let overview = rig.boss(&[]).await;
    assert_eq!(overview.code, 0, "{}", overview.err);
    for part in ["files\t", "docker\t", "api\t", "allows it"] {
        assert!(overview.out.contains(part), "{part}: {}", overview.out);
    }
    let help = rig.boss(&["files"]).await;
    assert!(help.out.contains("rast files ls [path=/]"), "{}", help.out);
    assert_eq!(rig.boss(&["files", "ls", "--help"]).await.out, help.out);

    // From the working folder, and as RAST calls it.
    let list = rig.boss(&["files", "ls", "."]).await;
    assert_eq!(list.code, 0, "{}", list.err);
    assert!(list.out.starts_with("kind\tsize\tmodifiedAt\tname\n"));
    assert!(list.out.contains("note.txt"), "{}", list.out);
    let text = rig.boss(&["files", "cat", "/work/note.txt"]).await;
    assert_eq!(text.out, "first\n\tsecond\n");
    let whole = rig.boss(&["files", "stat", "note.txt", "--json"]).await;
    let whole: Value = serde_json::from_str(&whole.out).unwrap();
    assert_eq!(whole["path"], "/work/note.txt");

    let raw = rig.boss(&["api", "get", "/api/jobs?perPage=5"]).await;
    assert!(raw.out.contains("perPage: 5"), "{}{}", raw.out, raw.err);
    assert_eq!(
        rig.boss(&["whoami"]).await.out,
        "boss (admin), in VS Code\n"
    );

    // What went wrong is said on stderr, with a code of its own.
    let missing = rig.boss(&["files", "cat", "nothing.txt"]).await;
    assert_eq!((missing.code, missing.out.as_str()), (1, ""));
    assert!(missing.err.starts_with("rast: "), "{}", missing.err);
    let wrong = rig.boss(&["files", "cat"]).await;
    assert_eq!(wrong.code, 2);
    assert!(wrong.err.contains("usage: rast files cat <path>"));
    assert_eq!(rig.boss(&["nothing"]).await.code, 2);
    assert!(rig.state.cli.asks.open(rig.boss).is_empty());
}

#[tokio::test]
async fn a_change_waits_for_the_person() {
    let rig = Rig::start().await;
    let (made, question) = rig
        .answered(&["files", "mkdir", "/new folder"], None, Word::Once)
        .await;
    assert_eq!(
        (made.code, made.out.as_str()),
        (0, "made\n"),
        "{}",
        made.err
    );
    assert!(rig.home().join("new folder").is_dir());
    assert_eq!(question.line, "rast files mkdir '/new folder'");
    assert_eq!(question.kind.as_deref(), Some("files mkdir"));
    assert_eq!(question.from, "VS Code");

    let (refused, _) = rig
        .answered(&["files", "mkdir", "/other"], None, Word::No)
        .await;
    assert_eq!(refused.code, 77);
    assert!(refused.err.contains("said no"), "{}", refused.err);
    assert!(!rig.home().join("other").exists());

    // For a while: the same kind of command is not asked about again.
    rig.answered(&["files", "mkdir", "/a"], None, Word::Awhile)
        .await;
    let next = rig.boss(&["files", "mkdir", "/b"]).await;
    assert_eq!(next.code, 0, "{}", next.err);
    assert!(rig.home().join("b").is_dir());
    // A job's end is the command's end.
    let (gone, _) = rig
        .answered(&["files", "rm", "/a", "/b"], None, Word::Once)
        .await;
    assert_eq!(
        (gone.code, gone.out.as_str()),
        (0, "in the recycle bin\n"),
        "{}",
        gone.err
    );
    assert!(!rig.home().join("a").exists());

    let logged: Vec<(String, String)> = sqlx::query_as(
        "SELECT object_path, result FROM audit_logs WHERE action = 'cli.run' ORDER BY id",
    )
    .fetch_all(&rig.state.db)
    .await
    .unwrap();
    // What was allowed for a while is written down as well.
    assert_eq!(logged.len(), 5, "{logged:?}");
    assert_eq!(logged[1].1, "failure");
}

#[tokio::test]
async fn what_reaches_far_is_asked_about_every_time_and_some_is_closed() {
    let rig = Rig::start().await;
    let (sent, question) = rig
        .answered(
            &["api", "PATCH", "/api/settings", "-"],
            Some(r#"{"siteName": "Mine"}"#),
            Word::Awhile,
        )
        .await;
    assert_eq!(sent.code, 0, "{}", sent.err);
    assert_eq!(question.kind, None);
    assert_eq!(question.input.as_deref(), Some(r#"{"siteName": "Mine"}"#));
    let (_, again) = rig
        .answered(
            &["api", "PATCH", "/api/settings", r#"{"siteName": "Two"}"#],
            None,
            Word::No,
        )
        .await;
    assert_eq!(again.kind, None, "it is asked about again");

    // A program cannot answer its own question, sign in or open a shell.
    for words in [
        &["api", "POST", "/api/cli/asks/x", r#"{"answer":"once"}"#][..],
        &["api", "GET", "/api/cli/asks"],
        &["api", "GET", "/api/auth/me"],
        &["api", "GET", "/api/%63li/asks"],
        &["api", "GET", "/api/files/../cli/asks"],
        &["api", "POST", "/api/desktop/requests/x/answer", "{}"],
        &["api", "GET", "/api/events"],
    ] {
        let closed = rig.boss(words).await;
        assert_eq!(closed.code, 77, "{words:?}: {}{}", closed.out, closed.err);
    }
    assert!(rig.state.cli.asks.open(rig.boss).is_empty());
}

#[tokio::test]
async fn it_speaks_for_its_own_account_while_that_may_use_it() {
    let rig = Rig::start().await;
    let alice = crate::users::find_by_username(&rig.state.db, "alice")
        .await
        .unwrap()
        .unwrap()
        .id;
    // Alice was not given VS Code: her workspace says nothing.
    let refused = rig.typed(alice, &["whoami"], None).await;
    assert_eq!(refused.code, 77);
    assert!(refused.err.contains("may no longer use VS Code"));

    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(rig.boss)
        .execute(&rig.state.db)
        .await
        .unwrap();
    assert_eq!(rig.boss(&["whoami"]).await.code, 77);
    sqlx::query("UPDATE users SET active = 1, must_change_password = 1 WHERE id = ?")
        .bind(rig.boss)
        .execute(&rig.state.db)
        .await
        .unwrap();
    assert_eq!(rig.boss(&["files", "ls"]).await.code, 77);
}

#[tokio::test]
async fn it_rests_while_somebody_with_less_visits() {
    use crate::auth::visit::{self, Maker, Rights};
    let rig = Rig::start().await;
    let boss = workspaces::account(&rig.state, rig.boss)
        .await
        .unwrap()
        .unwrap();
    for (rights, code) in [(Rights::Files, 77), (Rights::Apps, 77), (Rights::Same, 0)] {
        let by = Maker::Session("page".into());
        let (id, ticket) = visit::open(&boss, by, "Ann", "Mac", rights, false).unwrap();
        assert_eq!(rig.boss(&["whoami"]).await.code, 0, "not in yet");
        assert!(visit::take(&ticket).is_some() && visit::entered(&id, "theirs"));
        assert_eq!(rig.boss(&["whoami"]).await.code, code, "{rights:?}");
        assert!(visit::end(rig.boss, &id).is_some());
    }
    assert_eq!(rig.boss(&["whoami"]).await.code, 0);
}

#[tokio::test]
async fn an_app_package_brings_its_commands() {
    let rig = Rig::start().await;
    let commands = |name: &str| {
        json!({"name": name, "about": "Test notes", "commands": [
            {"name": "ls", "about": "List", "do": format!("GET /api/{name}/all")}
        ]})
    };
    rig.install("jot", "jot", Some(commands("jot")));
    // One that asks for another app's part, and one with RAST's own word.
    let mut foreign = commands("thief");
    foreign["commands"][0]["do"] = json!("GET /api/users");
    rig.install("thief", "thief", Some(foreign));
    rig.install(
        "files2",
        "files2",
        Some({
            let mut own = commands("files2");
            own["name"] = json!("files");
            own
        }),
    );
    let read = |app: &str| read_package(&rig.state.apps.get(app).unwrap());
    assert_eq!(read("jot").unwrap().unwrap().name, "jot");
    assert!(read("thief").unwrap_err().contains("not the app's own"));
    assert!(read("files2").unwrap_err().contains("RAST's own word"));
    let overview = rig.boss(&[]).await.out;
    assert!(overview.contains("jot\tTest notes"), "{overview}");
    assert!(!overview.contains("thief\t"), "{overview}");
    assert_eq!(overview.matches("files\t").count(), 1, "{overview}");
    let help = rig.boss(&["jot"]).await;
    assert!(help.out.contains("rast jot ls  # List"), "{}", help.out);
}

#[tokio::test]
async fn a_socket_opens_for_the_workspace_alone_and_closes_with_it() {
    let rig = Rig::start().await;
    let folder = folder(&rig.state.config.data_dir, &CODE, rig.boss);
    assert!(mounts(&rig.state.config.data_dir, &CODE, rig.boss).is_none());
    rig.state.cli.listen(&rig.state, &CODE, rig.boss);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder), 0o750);
    assert_eq!(mode(folder.parent().unwrap()), 0o750);
    assert_eq!(mode(&folder.join(SOCKET)), 0o660);
    let made = mounts(&rig.state.config.data_dir, &CODE, rig.boss).unwrap();
    assert_eq!(made[0], (folder.clone(), MOUNT));
    assert_eq!(made[1], (folder.join(SCRIPT), COMMAND));

    // Asked again it stays the same one; a lost one is made anew.
    let inode = || std::fs::metadata(folder.join(SOCKET)).unwrap().ino();
    let first = inode();
    rig.state.cli.keep(&rig.state, &CODE, &[rig.boss]);
    assert_eq!(inode(), first);
    std::fs::remove_file(folder.join(SOCKET)).unwrap();
    rig.state.cli.keep(&rig.state, &CODE, &[rig.boss]);
    assert_eq!(rig.boss(&["whoami"]).await.code, 0);

    rig.state.cli.close(&rig.state, &CODE, rig.boss);
    assert!(!folder.join(SOCKET).exists());
    // Programs without the command line get no folder.
    rig.state
        .cli
        .listen(&rig.state, &crate::codeserver::MYSQL, rig.boss);
    assert!(!rig.state.config.data_dir.join("cli/mysql").exists());
}

/// RAST's own commands name routes that exist, take the request they make
/// and ask where the gate says so.
#[tokio::test]
async fn every_command_of_rast_has_its_route() {
    let mut routes: Vec<String> = Vec::new();
    for folder in ["src/api", "src/mail"] {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(folder);
        for file in std::fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            if path.is_file() {
                let text = std::fs::read_to_string(path).unwrap();
                routes.extend(
                    text.split(".route(")
                        .skip(1)
                        .filter_map(|call| call.trim_start().strip_prefix('"')?.split('"').next())
                        .map(String::from),
                );
            }
        }
    }
    let known = |path: &str| {
        let parts: Vec<&str> = path.split('/').collect();
        routes.iter().any(|route| {
            let theirs: Vec<&str> = route.split('/').collect();
            theirs.len() == parts.len()
                && theirs
                    .iter()
                    .zip(&parts)
                    .all(|(a, b)| a == b || (a.starts_with('{') && b.starts_with('{')))
        })
    };
    let rig = Rig::start().await;
    let router = rig.state.cli.router.get().unwrap();
    let boss = workspaces::account(&rig.state, rig.boss)
        .await
        .unwrap()
        .unwrap();
    assert!(built_in().len() >= 10);
    let mut names = Vec::new();
    for table in built_in() {
        table
            .check()
            .unwrap_or_else(|e| panic!("{}: {e}", table.name));
        assert!(!names.contains(&&table.name), "{} twice", table.name);
        names.push(&table.name);
        for command in &table.commands {
            let (method, path) = command.route().unwrap();
            let name = format!("{} {}", table.name, command.name);
            assert!(known(path), "{name}: there is no {path}");
            assert!(!command.reads, "{name}: the gate decides for RAST's own");
            let filled: String = path
                .split('/')
                .map(|part| if part.starts_with('{') { "0" } else { part })
                .collect::<Vec<_>>()
                .join("/");
            let level = gate::decide(&method.parse::<Method>().unwrap(), &filled, &[], None);
            assert!(!matches!(level, Level::Never(_)), "{name} is closed");
            if method != "GET" {
                assert_ne!(level, Level::Free, "{name}");
            }
            args(&command.args).unwrap();
            let mut request = Request::builder()
                .method(method)
                .uri(&filled)
                .body(Body::empty())
                .unwrap();
            // Nothing is changed: a change without a body is refused, and
            // nothing is called `0`.
            if method == "GET" || path.contains('{') {
                request.extensions_mut().insert(boss.clone());
                let status = router.clone().oneshot(request).await.unwrap().status();
                assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{name}");
            }
        }
    }
}

#[test]
fn a_question_shows_what_will_really_run() {
    let words = |all: &[&str]| all.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(
        line(&words(&["files", "rm", "a b", "", "it's"])),
        "rast files rm 'a b' '' 'it'\\''s'"
    );
    // A line's end or a mark that turns the text round hides nothing.
    let shown = line(&words(&["files", "rm", "a\n\n\n\u{202e}txt.b"]));
    assert!(!shown.contains(['\n', '\u{202e}']), "{shown}");
    let long = line(&words(&["x", &"y".repeat(900)]));
    assert!(long.ends_with("more letters)"), "{long}");
}

#[test]
fn what_is_typed_arrives_word_by_word() {
    let (cwd, words, input) = typed(b"/home/x\x003\0files\0\0-\0piped\0in").unwrap();
    assert_eq!(cwd, "/home/x");
    assert_eq!(words, ["files", "", "-"]);
    assert_eq!(input.unwrap(), b"piped\0in");
    assert_eq!(typed(b"/\x001\0x\0rest").unwrap().2, None);
    for broken in [&b""[..], b"/", b"/\0x\0", b"/\x002\0one\0", b"/\099999\0"] {
        assert!(typed(broken).is_none(), "{broken:?}");
    }
}

/// An open page of the account that does what the desktop is asked, by
/// `says`; what it was asked is kept.
fn page(
    rig: &Rig,
    id: &'static str,
    says: impl Fn(&Value) -> Value + Send + 'static,
) -> Arc<Mutex<Vec<Value>>> {
    let (desk, boss) = (rig.state.desk.clone(), rig.boss);
    let open = desk.connect(boss, id).unwrap();
    let mut events = rig.state.events.subscribe();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    tokio::spawn(async move {
        let _open = open;
        while let Ok(event) = events.recv().await {
            if event.kind != crate::api::desktop_requests::EVENT {
                continue;
            }
            let request = event.data["id"].as_str().unwrap().to_string();
            // Not for somebody who visits this desktop.
            assert!(desk.claim(boss, &request, id, true).is_none());
            let Some(claimed) = desk.claim(boss, &request, id, false) else {
                continue;
            };
            let mut answer = says(&claimed);
            answer["page"] = json!(id);
            kept.lock().unwrap().push(claimed);
            desk.answer(boss, &request, id, answer);
        }
    });
    asked
}

#[tokio::test]
async fn the_desktop_is_used_with_the_persons_word() {
    let mut rig = Rig::start().await;
    let closed = rig.boss(&["desktop", "apps"]).await;
    assert_eq!(closed.code, 1);
    assert!(
        closed.err.contains("not open in a browser"),
        "{}",
        closed.err
    );

    let asked = page(&rig, "p-one", |claimed| {
        let params = &claimed["params"];
        if params["window"] == "secret" && params["guarded"] == false {
            return json!({"ok": false, "code": "guarded", "error": "each time"});
        }
        if params["window"] == "terminal" {
            return json!({"ok": false, "code": "closed", "error": "Terminal is closed"});
        }
        json!({"ok": true, "result": {"text": format!("did {}\u{1b}[2J", claimed["method"])}})
    });
    rig.agent = Some("CLAUDECODE");
    // Opening an app shows itself: nobody is asked.
    let opened = rig.boss(&["desktop", "open", "files", "/Downloads"]).await;
    assert_eq!(opened.code, 0, "{}", opened.err);
    assert_eq!(opened.out, "did \"hand.open\"\u{fffd}[2J\n");
    let first = asked.lock().unwrap()[0].clone();
    assert_eq!(first["app"], hand::APP);
    assert_eq!(first["hand"], "Claude");
    assert_eq!(first["params"]["path"], "/Downloads");

    // Looking and clicking: once for all of it, for a while.
    let (looked, question) = rig.answered(&["desktop", "look"], None, Word::Awhile).await;
    assert_eq!(looked.code, 0, "{}", looked.err);
    assert_eq!(question.kind.as_deref(), Some(hand::KIND));
    assert_eq!(question.from, "Claude in VS Code");
    assert!(question.about.unwrap().contains("clicks and types"));
    let clicked = rig.boss(&["desktop", "click", "4"]).await;
    assert_eq!(clicked.code, 0, "{}", clicked.err);
    // On the page of before.
    assert_eq!(
        asked.lock().unwrap().last().unwrap()["params"]["named"],
        true
    );

    // The server's own files are asked about all the same, each time.
    for _ in 0..2 {
        let (seen, question) = rig
            .answered(&["desktop", "look", "secret"], None, Word::Once)
            .await;
        assert_eq!(seen.code, 0, "{}", seen.err);
        assert_eq!(
            (question.kind, question.about.as_deref()),
            (None, Some(hand::GUARDED))
        );
    }
    let no = rig
        .answered(&["desktop", "open", "files", "/server/etc"], None, Word::No)
        .await;
    assert_eq!(no.0.code, 77);
    // What the page keeps closed stays so.
    let shell = rig.boss(&["desktop", "look", "terminal"]).await;
    assert_eq!(
        (shell.code, shell.err.as_str()),
        (77, "rast: Terminal is closed\n")
    );
    assert_eq!(rig.boss(&["desktop", "fly"]).await.code, 2);
    // Stop: nothing for a moment, and then it is asked about again.
    rig.state.cli.stop(rig.boss);
    for words in [["desktop", "apps"], ["desktop", "look"]] {
        let stopped = rig.boss(&words).await;
        assert_eq!(stopped.code, 77);
        assert!(stopped.err.contains("pressed Stop"), "{}", stopped.err);
    }
    rig.state.cli.hands.lock().unwrap().clear();
    let again = rig
        .answered(&["desktop", "click", "4"], None, Word::No)
        .await;
    assert_eq!(again.0.code, 77);
}

#[tokio::test]
async fn what_a_click_sends_is_asked_about_like_a_command() {
    let rig = Rig::start().await;
    let boss = workspaces::account(&rig.state, rig.boss)
        .await
        .unwrap()
        .unwrap();
    // Whatever arrives says what it got.
    let app = Router::new()
        .fallback(|body: String| async move { format!("got {body}") })
        .layer(axum::middleware::from_fn_with_state(
            rig.state.clone(),
            hand::check,
        ));
    let send = |method: &str, path: &str, body: Value, marked: bool| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if marked {
            request = request.header(hand::MARK, "click%20button%20%E2%80%9CDelete%E2%80%9D");
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request.extensions_mut().insert(boss.clone());
        let app = app.clone();
        async move {
            let answer = app.oneshot(request).await.unwrap();
            let status = answer.status().as_u16();
            let body = axum::body::to_bytes(answer.into_body(), 9999)
                .await
                .unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }
    };
    let answering = |word: Word| {
        let rig = &rig;
        async move {
            for _ in 0..200 {
                if let Some(question) = rig.state.cli.asks.open(rig.boss).pop() {
                    assert!(rig.state.cli.asks.answer(rig.boss, &question.id, word));
                    return question;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("nobody was asked");
        }
    };
    let body = json!({"paths": ["/a.txt"]});
    // The person's own click, and what the person allowed with the desktop.
    for (path, marked) in [
        ("/api/files/trash/delete", false),
        ("/api/files/mkdir", true),
        ("/api/desktop/session/changes", true),
        ("/api/webstorage/x", true),
    ] {
        let (status, got) = send("POST", path, body.clone(), marked).await;
        assert_eq!((status, got), (200, format!("got {body}")), "{path}");
    }
    // Further than that: each time, and the request goes on as it was.
    let (done, _) = tokio::join!(
        send("POST", "/api/files/delete", body.clone(), true),
        answering(Word::Once)
    );
    assert_eq!(done.0, 200);
    let (done, question) = tokio::join!(
        send("POST", "/api/files/trash/delete", body.clone(), true),
        answering(Word::Once)
    );
    assert_eq!(done, (200, format!("got {body}")));
    assert_eq!(question.line, "click button “Delete”");
    assert_eq!(question.kind, None);
    assert!(question
        .about
        .unwrap()
        .ends_with("POST /api/files/trash/delete"));
    let server = json!({"path": "/server/etc/x"});
    let (refused, _) = tokio::join!(
        send("POST", "/api/files/mkdir", server, true),
        answering(Word::No)
    );
    assert_eq!(refused.0, 403);
    // And never: its own questions, sign-ins, shells, who may come in.
    for path in [
        "/api/cli/asks/x",
        "/api/auth/password",
        "/api/visits",
        "/api/terminal",
    ] {
        assert_eq!(send("POST", path, json!({}), true).await.0, 403, "{path}");
    }
    assert!(rig.state.cli.asks.open(rig.boss).is_empty());
}

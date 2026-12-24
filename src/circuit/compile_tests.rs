use super::*;
use crate::api::apps::access_test_support::{Session, TestServer};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::io::{Cursor, Write};
use tokio::net::UnixListener;

#[test]
fn builds_are_bounded_globally_and_per_owner() {
    let builds = Builds::default();
    let first = builds.reserve(1).unwrap();
    assert!(builds.reserve(1).is_err());
    let other = builds.reserve(2).unwrap();
    assert!(builds.reserve(3).is_err());
    drop((first, other));
    for _ in 1..20 {
        drop(builds.reserve(1).unwrap());
    }
    assert!(matches!(
        builds.reserve(1),
        Err(AppError::TooManyRequests { .. })
    ));
    assert!(builds.reserve(2).is_ok());
}

async fn post_api(
    server: &TestServer,
    session: &Session,
    op: &str,
    body: Value,
    expected: StatusCode,
) -> Value {
    let (code, _, value) = server
        .request(
            "POST",
            &format!("/api/circuit-studio/v1/{op}"),
            Some(body),
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(code, expected, "{op}: {value}");
    value
}

fn workspace(board: Board) -> Vec<u8> {
    let (model, chip) = match board {
        Board::Classic => ("ESP32_DevKitC", "ESP32"),
        Board::C3 => ("ESP32_C3_DevKitC_02", "ESP32-C3"),
        Board::P4 => unreachable!("PICSimLab has no ESP32-P4"),
    };
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("picsimlab_workspace/picsimlab.ini", opts)
        .unwrap();
    writeln!(zip, "picsimlab_lab = \"{model}\"").unwrap();
    zip.start_file(
        format!("picsimlab_workspace/mdump_{model}_{chip}.bin"),
        opts,
    )
    .unwrap();
    zip.write_all(&vec![0; 4 * 1024 * 1024]).unwrap();
    zip.finish().unwrap().into_inner()
}

async fn receive(
    listener: &UnixListener,
    op: &str,
    owner: i64,
    data: &[u8],
) -> (BufReader<UnixStream>, Value) {
    receive_on(listener, op, owner, "classic", data).await
}

async fn receive_on(
    listener: &UnixListener,
    op: &str,
    owner: i64,
    board: &str,
    data: &[u8],
) -> (BufReader<UnixStream>, Value) {
    let (io, _) = listener.accept().await.unwrap();
    let mut io = BufReader::new(io);
    let mut line = String::new();
    io.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["op"], op);
    assert_eq!(request["owner"], owner);
    assert_eq!(request["board"], board);
    assert_eq!(request["version"], "1.0.0");
    assert_eq!(request["size"], data.len());
    if op == "compile" {
        assert_eq!(request.get("generation"), Some(&Value::Null));
    }
    let mut bytes = vec![0; data.len()];
    io.read_exact(&mut bytes).await.unwrap();
    assert!(data == bytes);
    (io, request["generation"].clone())
}

async fn reply(mut io: BufReader<UnixStream>, generation: &Value, data: &[u8]) {
    let state = if generation.is_null() {
        "stopped"
    } else {
        "running"
    };
    let result = json!({"ok":true, "state":state, "generation": generation, "size":data.len()});
    io.write_all(format!("{result}\n").as_bytes())
        .await
        .unwrap();
    io.write_all(data).await.unwrap();
}

async fn fixture() -> (
    tempfile::TempDir,
    UnixListener,
    TestServer,
    i64,
    Session,
    tokio::sync::watch::Sender<bool>,
) {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("circuit.sock")).unwrap();
    let server = TestServer::start_with_docker(&dir.path().join("worker.sock")).await;
    let password = format!("Pw-{}!a", uuid::Uuid::new_v4());
    let owner = server
        .create_user("sketch", &password, crate::auth::Role::Admin)
        .await;
    let session = server.login("sketch", &password).await;
    let spec = serde_json::from_value(json!({"id": APP_ID, "window": {"sdk":1,"entry":"app.js"}}))
        .unwrap();
    server
        .state
        .apps
        .insert_for_tests(App::for_tests(APP_ID, spec, dir.path().to_owned()));
    let pro = pro::tests::fixture(&server.state, true);
    (dir, listener, server, owner, session, pro)
}

#[tokio::test]
async fn source_edits_and_compile_recheck_the_live_session() {
    let (_dir, listener, server, owner, session, pro) = fixture().await;
    let post = |op: &'static str, body, code| post_api(&server, &session, op, body, code);
    let path = "/main.cpp";
    let input = json!({"path":path,"source":"é".repeat(32768)});
    let saved = post("source/save", input.clone(), StatusCode::OK).await;
    assert!(saved.get("source").is_none());
    assert_eq!(saved["path"], path);
    let opened = post("source/open", json!({"path":path}), StatusCode::OK).await;
    assert_eq!(opened["source"], input["source"]);
    assert_eq!(opened["revision"], saved["revision"]);
    post("source/save", input, StatusCode::CONFLICT).await;
    let edit = json!({"path":path,"source":"new", "revision":saved["revision"]});
    post("source/save", edit.clone(), StatusCode::OK).await;
    post("source/save", edit, StatusCode::CONFLICT).await;
    post(
        "source/save",
        json!({"path":path,"source":"é".repeat(32769)}),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    std::fs::write(
        server.state.storage.home_dir("sketch").join("invalid.cpp"),
        [255],
    )
    .unwrap();
    post(
        "source/open",
        json!({"path":"/invalid.cpp"}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let archive = workspace(Board::Classic);
    assert!(matches!(
        files::compiled(archive.clone(), Board::C3).await,
        Err(AppError::Unavailable(_))
    ));
    let compile =
        |generation: &Value| json!({"source":"code", "board":"classic", "generation":generation});
    let stopped = Value::Null;
    let broker = async {
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (io, _) = receive(&listener, "compile", owner, b"code").await;
        reply(io, &stopped, &archive).await;
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (io, id) = receive(&listener, "start", owner, &archive).await;
        assert!(valid_generation(id.as_str().unwrap()));
        reply(io, &id, &[]).await;
        id
    };
    let (running, id) = timeout(Duration::from_secs(30), async {
        tokio::join!(
            post("compile-run", compile(&stopped), StatusCode::OK),
            broker
        )
    })
    .await
    .unwrap();
    assert_eq!(
        running,
        json!({"generation": id, "state":"running", "compiled":true, "studio":false, "board":"classic", "path":null,"revision":null})
    );
    let status = || async {
        let (io, generation) = receive(&listener, "status", owner, &[]).await;
        assert_eq!(generation, id);
        reply(io, &id, &[]).await;
    };
    let active = json!({"generation":id});
    let attempts = async {
        post("restart", active.clone(), StatusCode::CONFLICT).await;
        post("compile-run", compile(&stopped), StatusCode::CONFLICT).await;
        let failed = post("compile-run", compile(&id), StatusCode::BAD_REQUEST).await;
        assert_eq!(failed["error"]["message"], "line 1: error");
        post("compile-run", compile(&id), StatusCode::CONFLICT).await;
        post("compile-run", compile(&id), StatusCode::FORBIDDEN).await;
    };
    let broker = async {
        status().await;
        status().await;
        status().await;
        let (mut io, _) = receive(&listener, "compile", owner, b"code").await;
        io.write_all(b"{\"ok\":false,\"compile_error\":true,\"error\":\"line 1: error\"}\n")
            .await
            .unwrap();
        status().await;
        let (building, _) = receive(&listener, "compile", owner, b"code").await;
        // Stop must not wait for the in-flight build, and the build must not
        // restart the stopped generation even though its DB record remains.
        let stop = async {
            status().await;
            let (io, generation) = receive(&listener, "stop", owner, &[]).await;
            assert_eq!(generation, id);
            reply(io, &stopped, &[]).await;
        };
        tokio::join!(post("stop", active.clone(), StatusCode::OK), stop);
        reply(building, &stopped, &archive).await;
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        // Simulate an entitled build losing its grant before it finishes.
        status().await;
        let (io, _) = receive(&listener, "compile", owner, b"code").await;
        pro.send(false).unwrap();
        reply(io, &stopped, &archive).await;
    };
    timeout(Duration::from_secs(30), async {
        tokio::join!(attempts, broker)
    })
    .await
    .unwrap();
    assert_eq!(
        Project::read(&server.state, owner)
            .await
            .unwrap()
            .unwrap()
            .generation,
        id
    );
}

#[tokio::test]
async fn cross_board_compile_replaces_only_the_original_project() {
    let (_dir, listener, server, owner, session, _pro) = fixture().await;
    let post = |op: &'static str, body, code| post_api(&server, &session, op, body, code);
    let stopped = Value::Null;
    let c3 = workspace(Board::C3);
    let classic = workspace(Board::Classic);
    let client = async {
        let current = post("start", json!({"board":"classic"}), StatusCode::OK).await;
        let next = post(
            "compile-run",
            json!({"board":"c3", "source":"new", "generation":current["generation"]}),
            StatusCode::OK,
        )
        .await;
        assert_ne!(next["generation"], current["generation"]);
        assert_eq!(next["board"], "c3");
        assert_eq!(next["compiled"], true);
        post(
            "compile-run",
            json!({"board":"classic", "source":"late", "generation":next["generation"]}),
            StatusCode::CONFLICT,
        )
        .await;
    };
    let broker = async {
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (io, original) = receive(&listener, "start", owner, &[]).await;
        reply(io, &original, &[]).await;
        let (io, id) = receive(&listener, "status", owner, &[]).await;
        assert_eq!(id, original);
        reply(io, &original, &[]).await;
        let (io, _) = receive_on(&listener, "compile", owner, "c3", b"new").await;
        reply(io, &stopped, &c3).await;
        for op in ["status", "stop"] {
            let (io, id) = receive(&listener, op, owner, &[]).await;
            assert_eq!(id, original);
            reply(io, if op == "stop" { &stopped } else { &original }, &[]).await;
        }
        let (io, switched) = receive_on(&listener, "start", owner, "c3", &c3).await;
        assert_ne!(switched, original);
        reply(io, &switched, &[]).await;
        let (io, id) = receive_on(&listener, "status", owner, "c3", &[]).await;
        assert_eq!(id, switched);
        reply(io, &switched, &[]).await;
        let (io, _) = receive(&listener, "compile", owner, b"late").await;
        // Isolate the snapshot guard: only the original board changes, not
        // the generation. The new live board even matches the build target.
        let replacement = {
            let _guard = server.state.circuit.lock(owner).await;
            let mut project = Project::read(&server.state, owner).await.unwrap().unwrap();
            assert_eq!(project.board, Board::C3);
            project.board = Board::Classic;
            project.record(&server.state, owner).await.unwrap();
            project
        };
        reply(io, &stopped, &classic).await;
        let (io, id) = receive(&listener, "status", owner, &[]).await;
        assert_eq!(id, switched);
        reply(io, &switched, &[]).await;
        replacement
    };
    let ((), replacement) = timeout(Duration::from_secs(30), async {
        tokio::join!(client, broker)
    })
    .await
    .unwrap();
    assert!(Project::read(&server.state, owner).await.unwrap() == Some(replacement));
}

/// The worker's side of one request for the circuit editor.
async fn editor(listener: &UnixListener, op: &str) -> (BufReader<UnixStream>, Value, Vec<u8>) {
    let (io, _) = listener.accept().await.unwrap();
    let mut io = BufReader::new(io);
    let mut line = String::new();
    io.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (&request["op"], &request["studio"]),
        (&json!(op), &json!(true))
    );
    let mut bytes = vec![0; request["size"].as_u64().unwrap() as usize];
    io.read_exact(&mut bytes).await.unwrap();
    (io, request, bytes)
}

#[tokio::test]
async fn the_editor_runs_its_files_with_its_diagram() {
    let (_dir, listener, server, owner, session, _pro) = fixture().await;
    let post = |op: &'static str, body, code| post_api(&server, &session, op, body, code);
    let stopped = Value::Null;
    let project = json!({"board":"c3", "files":{"sketch.ino":"code", "a.h":"int a;"}, "diagram":{"parts":[]}, "generation":null});
    let broker = async {
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (mut io, request, files) = editor(&listener, "compile").await;
        assert_eq!(
            (&request["board"], &request["generation"]),
            (&json!("c3"), &stopped)
        );
        let files: Value = serde_json::from_slice(&files).unwrap();
        assert_eq!(files, json!({"board":"c3", "files":project["files"]}));
        let mistakes = json!({"errors":[{"file":"sketch.ino","line":1,"column":2,"message":"no"}],"text":"no"});
        let told = json!({"ok":false,"compile_error":true,"error":"","mistakes":mistakes});
        io.write_all(format!("{told}\n").as_bytes()).await.unwrap();
        // The second attempt works.
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (io, _, _) = editor(&listener, "compile").await;
        reply(io, &stopped, b"flash").await;
        let (io, _) = receive(&listener, "status", owner, &[]).await;
        reply(io, &stopped, &[]).await;
        let (io, request, start) = editor(&listener, "start").await;
        let diagram = br#"{"parts":[]}"#;
        assert_eq!(start[..4], (diagram.len() as u32).to_le_bytes());
        assert_eq!(start[4..], [&diagram[..], b"flash"].concat());
        let id = request["generation"].clone();
        reply(io, &id, &[]).await;
        id
    };
    let client = async {
        let failed = post("studio/run", project.clone(), StatusCode::OK).await;
        assert_eq!(failed["mistakes"]["errors"][0]["line"], 1);
        assert!(failed.get("state").is_none());
        post("studio/run", project.clone(), StatusCode::OK).await
    };
    let (running, id) = timeout(Duration::from_secs(30), async {
        tokio::join!(client, broker)
    })
    .await
    .unwrap();
    assert_eq!(
        running,
        json!({"generation": id, "state":"running", "compiled":false, "studio":true, "board":"c3", "path":null,"revision":null})
    );

    // PICSimLab's commands leave it alone; a new run ends it first.
    let broker = async {
        for _ in 0..2 {
            let (io, _, _) = editor(&listener, "status").await;
            reply(io, &id, &[]).await;
        }
        let (io, _, _) = editor(&listener, "status").await;
        reply(io, &id, &[]).await;
        let (io, _, _) = editor(&listener, "compile").await;
        reply(io, &stopped, b"flash").await;
        for op in ["status", "stop"] {
            let (io, request, _) = editor(&listener, op).await;
            assert_eq!(request["generation"], id);
            reply(io, if op == "stop" { &stopped } else { &id }, &[]).await;
        }
        let (io, request, _) = editor(&listener, "start").await;
        let next = request["generation"].clone();
        assert_ne!(next, id);
        reply(io, &next, &[]).await;
        let (io, _, _) = editor(&listener, "stop").await;
        reply(io, &stopped, &[]).await;
        next
    };
    let client = async {
        let active = json!({"generation":id});
        post("restart", active, StatusCode::CONFLICT).await;
        let save = json!({"generation":id, "path":"/lab.pzw"});
        post("save", save, StatusCode::CONFLICT).await;
        let mut again = project.clone();
        again["generation"] = id.clone();
        post("studio/run", again, StatusCode::OK).await
    };
    let (next, id) = timeout(Duration::from_secs(30), async {
        tokio::join!(
            async {
                let next = client.await;
                // Access that ends stops the editor's simulation like any other.
                server.state.apps.remove_for_tests("pro");
                sweep(&server.state, owner).await.unwrap();
                next
            },
            broker
        )
    })
    .await
    .unwrap();
    assert_eq!(next["generation"], id);
}

#[tokio::test]
async fn the_editor_refuses_what_is_too_large_and_what_is_no_diagram() {
    let (_dir, _listener, server, _owner, session, _pro) = fixture().await;
    let post = |body, code| post_api(&server, &session, "studio/run", body, code);
    let run = |code: String, diagram: Value| json!({"board":"c3", "files":{"sketch.ino":code}, "diagram":diagram, "generation":null});
    let large = " ".repeat(1024 * 1024);
    post(run(large.clone(), json!({})), StatusCode::PAYLOAD_TOO_LARGE).await;
    post(
        run("a".into(), json!({"note":large})),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    for bad in [
        run("a".into(), json!([])),
        json!({"board":"c3", "files":["a"], "diagram":{}, "generation":null}),
        json!({"board":"uno", "files":{}, "diagram":{}, "generation":null}),
        json!({"board":"c3", "files":{}, "diagram":{}, "generation":null, "owner":1}),
    ] {
        let (code, _, _) = server
            .request(
                "POST",
                "/api/circuit-studio/v1/studio/run",
                Some(bad),
                session.headers_with_csrf(),
            )
            .await;
        assert!(code.is_client_error());
    }
}

#[tokio::test]
async fn circuit_projects_are_files_with_revisions() {
    let (_dir, _listener, server, _owner, session, _pro) = fixture().await;
    let post = |op: &'static str, body, code| post_api(&server, &session, op, body, code);
    let path = "/Lamp.circuit";
    let text =
        json!({"format":"rast-circuit", "files":{"sketch.ino":"é".repeat(100_000)}}).to_string();
    let saved = post(
        "source/save",
        json!({"path":path,"source":text}),
        StatusCode::OK,
    )
    .await;
    let opened = post("source/open", json!({"path":path}), StatusCode::OK).await;
    assert_eq!(
        (&opened["source"], &opened["revision"]),
        (&json!(text), &saved["revision"])
    );
    post(
        "source/save",
        json!({"path":path,"source":text}),
        StatusCode::CONFLICT,
    )
    .await;
    let next = json!({"path":path, "source":"{}", "revision":saved["revision"]});
    post("source/save", next, StatusCode::OK).await;
    post(
        "source/save",
        json!({"path":"/b.circuit","source":"void setup() {}"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    post(
        "source/save",
        json!({"path":"/b.json","source":"{}"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
}

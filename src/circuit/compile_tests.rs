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
    for _ in 1..10 {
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

fn workspace() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("picsimlab_workspace/picsimlab.ini", opts)
        .unwrap();
    writeln!(zip, "picsimlab_lab = \"ESP32_DevKitC\"").unwrap();
    zip.start_file("picsimlab_workspace/mdump_ESP32_DevKitC_ESP32.bin", opts)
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
    let (io, _) = listener.accept().await.unwrap();
    let mut io = BufReader::new(io);
    let mut line = String::new();
    io.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["op"], op);
    assert_eq!(request["owner"], owner);
    assert_eq!(request["board"], "classic");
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

#[tokio::test]
async fn source_edits_and_compile_recheck_the_live_session() {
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

    let archive = workspace();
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
        json!({"generation": id, "state":"running", "compiled":true, "board":"classic", "path":null,"revision":null})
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

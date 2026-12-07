//! Every realtime event the server publishes must be one the browser listens
//! for. Named SSE events only reach `EventSource` listeners registered for that
//! exact name, so a kind missing from `KNOWN_EVENTS` in
//! `frontend/src/core/sse.ts` is silently dropped by every open window.

use std::{collections::BTreeSet, fs, path::Path};

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Literal kinds passed to `publish("…")`, ignoring whitespace and newlines
/// between the parenthesis and the string. Kinds without a dot are test
/// fixtures (`"noop"`, `"a"`) and are skipped.
fn published_kinds(source: &str) -> Vec<String> {
    let mut kinds = Vec::new();
    for call in [
        "publish(",
        "publish_user(",
        "publish_admin(",
        "publish_scoped(",
    ] {
        let mut rest = source;
        while let Some(i) = rest.find(call) {
            rest = &rest[i + call.len()..];
            let trimmed = rest.trim_start();
            if let Some(body) = trimmed.strip_prefix('"') {
                if let Some(end) = body.find('"') {
                    let kind = &body[..end];
                    if kind.contains('.') {
                        kinds.push(kind.to_string());
                    }
                }
            }
        }
    }
    kinds
}

fn known_events(sse: &str) -> BTreeSet<String> {
    let start = sse
        .find("const KNOWN_EVENTS")
        .expect("KNOWN_EVENTS in sse.ts");
    let list = &sse[start..start + sse[start..].find("];").expect("end of KNOWN_EVENTS")];
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

#[test]
fn every_published_event_kind_reaches_the_browser() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut published = BTreeSet::new();
    for file in files {
        published.extend(published_kinds(&fs::read_to_string(file).unwrap()));
    }
    let known = known_events(&fs::read_to_string(root.join("frontend/src/core/sse.ts")).unwrap());
    assert!(
        published.contains("package.changed"),
        "scanner found {published:?}"
    );
    let missing: Vec<_> = published.difference(&known).collect();
    assert!(
        missing.is_empty(),
        "published but not in KNOWN_EVENTS (frontend/src/core/sse.ts): {missing:?}"
    );
}

#[test]
fn scanner_handles_multiline_calls() {
    let src = "x.publish(\n    \"package.catalog\",\n json!({}));\nevents.publish(\"noop\", v);\nself.publish(KIND, v);";
    assert_eq!(published_kinds(src), vec!["package.catalog".to_string()]);
    let more = "e.publish_user(\"terminal.changed\", 1, v); e.publish_admin(\"a.b\", v); e.publish_scoped(\"c.d\", s, v); e.publish_scoped(KIND, s, v);";
    let mut found = published_kinds(more);
    found.sort();
    assert_eq!(found, ["a.b", "c.d", "terminal.changed"]);
}

/// App servers' status changes reach the browser as `app.server` (to
/// administrators). The supervisor names the kind through a constant, which
/// the scanner above does not see, so this checks it is there and the value
/// is the documented one.
#[test]
fn app_server_status_changes_are_published_as_app_server() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(rast::apphost::SERVER_EVENT, "app.server");
    let supervisor = fs::read_to_string(root.join("src/apphost/mod.rs")).unwrap();
    assert!(
        supervisor.contains("SERVER_EVENT,\n            EventScope::Admin"),
        "the supervisor publishes SERVER_EVENT to administrators only"
    );
    let known = known_events(&fs::read_to_string(root.join("frontend/src/core/sse.ts")).unwrap());
    assert!(
        known.iter().any(|kind| kind == rast::apphost::SERVER_EVENT),
        "app.server is missing from KNOWN_EVENTS (frontend/src/core/sse.ts)"
    );
}

/// Hardware kinds are published through constants and `publish_scoped`, which
/// the literal scanner above does not see: each constant has its documented
/// value and is in `KNOWN_EVENTS`. `terminal.changed` goes out through
/// `publish_user` with a literal, so it is listed here by name.
#[test]
fn hardware_and_terminal_kinds_reach_the_browser() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(rast::hardware::EVENT, "hardware.changed");
    assert_eq!(
        rast::hardware::lease_service::LEASES_EVENT,
        "hardware.leases"
    );
    assert_eq!(
        rast::hardware::lease_service::GRANTS_EVENT,
        "hardware.grants"
    );
    let known = known_events(&fs::read_to_string(root.join("frontend/src/core/sse.ts")).unwrap());
    assert_eq!(rast::sessions::service::SESSIONS_EVENT, "hardware.sessions");
    for kind in [
        rast::hardware::EVENT,
        rast::hardware::lease_service::LEASES_EVENT,
        rast::hardware::lease_service::GRANTS_EVENT,
        rast::sessions::service::SESSIONS_EVENT,
        "terminal.changed",
    ] {
        assert!(known.contains(kind), "{kind} is missing from KNOWN_EVENTS");
    }
}

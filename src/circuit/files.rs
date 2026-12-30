//! PICSimLab projects are untrusted archives. Inspect bytes in memory, never
//! unpack them in the web server. File Station remains the storage authority.
use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    state::AppState,
    storage::{
        ops,
        safe_path::{self, Access},
        Storage,
    },
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::{
    collections::HashSet,
    io::{Cursor, Read},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const MAX_SOURCE: usize = 64 * 1024;
/// A project of the circuit editor: its files and its diagram.
pub(super) const MAX_CIRCUIT: usize = 2 * 1024 * 1024;
const MAX: u64 = 16 * 1024 * 1024;
const EXPANDED: u64 = 64 * 1024 * 1024;
// Serialize overlapping Save As operations across accounts on shared folders.
// The critical section covers only committing data, not the emulator RPC.
static COMMIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn invalid() -> AppError {
    AppError::bad_request("Invalid or unsupported ESP32 PICSimLab workspace")
}
fn large() -> AppError {
    AppError::PayloadTooLarge("RAST Circuit Studio accepts .pzw files up to 16 MiB")
}
fn conflict() -> AppError {
    AppError::conflict("File has changed. Reopen it or save a new copy.")
}
#[derive(Clone, Copy)]
enum Kind {
    Workspace,
    Source,
    Circuit,
}
impl Kind {
    /// The text files: a sketch, or a project of the circuit editor.
    fn text(path: &str) -> Self {
        if path.to_ascii_lowercase().ends_with(".circuit") {
            Self::Circuit
        } else {
            Self::Source
        }
    }
    fn limit(self) -> u64 {
        match self {
            Self::Workspace => MAX,
            Self::Source => MAX_SOURCE as u64,
            Self::Circuit => MAX_CIRCUIT as u64,
        }
    }
    fn too_large(self) -> AppError {
        match self {
            Self::Workspace => large(),
            Self::Source => AppError::PayloadTooLarge("Source files must not exceed 64 KiB"),
            Self::Circuit => AppError::PayloadTooLarge("Circuit projects can be up to 2 MiB"),
        }
    }
    fn parts(self, path: &str) -> AppResult<(&str, &str)> {
        let (extension, message) = match self {
            Self::Workspace => (".pzw", "Expected an absolute .pzw path"),
            Self::Source => (".cpp", "Expected an absolute .cpp path"),
            Self::Circuit => (".circuit", "Expected an absolute .circuit path"),
        };
        let invalid = || AppError::bad_request(message);
        if !path.starts_with('/')
            || path.len() > 2048
            || path.contains('\\')
            || path.chars().any(char::is_control)
            || path[1..].split('/').any(|s| matches!(s, "" | "." | ".."))
        {
            return Err(invalid());
        }
        let (dir, name) = path.rsplit_once('/').ok_or_else(invalid)?;
        if name.len() <= extension.len() || !name.to_ascii_lowercase().ends_with(extension) {
            return Err(invalid());
        }
        safe_path::validate_new_name(name)?;
        Ok((if dir.is_empty() { "/" } else { dir }, name))
    }
}
fn revision(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
fn inspect(data: &[u8]) -> AppResult<&'static str> {
    if data.len() as u64 > MAX {
        return Err(large());
    }
    let mut z = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| invalid())?;
    if z.len() > 2048 || z.is_empty() {
        return Err(invalid());
    }
    let mut remaining = EXPANDED;
    let mut names = HashSet::new();
    let mut board = None;
    for n in 0..z.len() {
        let mut f = z.by_index(n).map_err(|_| invalid())?;
        let name = f.name().map_err(|_| invalid())?.into_owned();
        if name.len() > 1024
            || !name.starts_with("picsimlab_workspace/")
            || name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || name
                .trim_end_matches('/')
                .split('/')
                .any(|s| matches!(s, "" | "." | ".."))
            || !names.insert(name.clone())
            || f.encrypted()
            || f.is_symlink()
            || !matches!(
                f.unix_mode().unwrap_or_default() & 0o170000,
                0 | 0o100000 | 0o040000
            )
        {
            return Err(invalid());
        }
        let size = f.size();
        remaining = remaining.checked_sub(size).ok_or_else(large)?;
        let mut bounded = (&mut f).take(size + 1);
        if name == "picsimlab_workspace/picsimlab.ini" {
            if size > 128 * 1024 {
                return Err(invalid());
            }
            let mut ini = String::new();
            bounded.read_to_string(&mut ini).map_err(|_| invalid())?;
            if ini.len() as u64 != size {
                return Err(invalid());
            }
            for line in ini.lines() {
                if let Some((key, v)) = line.split_once('=') {
                    if key.trim() == "picsimlab_lab" {
                        if board.is_some() {
                            return Err(invalid());
                        }
                        board = Some(match v.trim() {
                            "\"ESP32_DevKitC\"" => "classic",
                            "\"ESP32_C3_DevKitC_02\"" => "c3",
                            _ => return Err(invalid()),
                        });
                    }
                }
            }
        } else if std::io::copy(&mut bounded, &mut std::io::sink()).map_err(|_| invalid())? != size
        {
            return Err(invalid());
        }
    }
    board.ok_or_else(invalid)
}
async fn checked(data: Vec<u8>) -> AppResult<(Vec<u8>, String, String)> {
    tokio::task::spawn_blocking(move || {
        let board = inspect(&data)?.to_owned();
        let rev = revision(&data);
        Ok((data, board, rev))
    })
    .await
    .map_err(|_| AppError::internal("Cannot check workspace"))?
}
async fn read(
    kind: Kind,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<Vec<u8>> {
    kind.parts(path)?;
    let max = kind.limit();
    let file = ops::require_file(pool, storage, user, path, Access::Read).await?;
    let meta = tokio::fs::symlink_metadata(&file.physical).await?;
    if meta.len() > max {
        return Err(kind.too_large());
    }
    let fd = safe_path::open_read_no_follow_async(&file.physical).await?;
    safe_path::verify_same_inode(&fd.metadata().await?, &meta)?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    fd.take(max + 1).read_to_end(&mut data).await?;
    if data.len() as u64 > max {
        return Err(kind.too_large());
    }
    Ok(data)
}
pub(super) async fn load(
    state: &AppState,
    user: &AuthUser,
    path: &str,
) -> AppResult<(Vec<u8>, String, String)> {
    checked(read(Kind::Workspace, &state.db, &state.storage, user, path).await?).await
}
pub(super) async fn check_revision(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    expected: &str,
) -> AppResult<()> {
    let data = read(Kind::Workspace, &state.db, &state.storage, user, path)
        .await
        .map_err(|error| match error {
            AppError::NotFound(_) | AppError::PayloadTooLarge(_) => conflict(),
            other => other,
        })?;
    if tokio::task::spawn_blocking(move || revision(&data)).await? != expected {
        return Err(conflict());
    }
    Ok(())
}
async fn store(
    kind: Kind,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    expected: Option<&str>,
    data: &[u8],
) -> AppResult<ops::EntryDto> {
    let (dir, name) = kind.parts(path)?;
    let _lock = COMMIT.lock().await;
    let size = data.len() as u64;
    let mut plan =
        ops::plan_upload(pool, storage, user, dir, name, expected.is_some(), size).await?;
    let staged = async {
        plan.file.write_all(data).await?;
        plan.file.flush().await?;
        if let Some(want) = expected {
            let prev = read(kind, pool, storage, user, path)
                .await
                .map_err(|e| match e {
                    AppError::NotFound(_) | AppError::PayloadTooLarge(_) => conflict(),
                    e => e,
                })?;
            if revision(&prev) != want {
                return Err(conflict());
            }
        } else if tokio::fs::try_exists(&plan.target_path).await? {
            return Err(conflict());
        }
        Ok::<(), AppError>(())
    }
    .await;
    if let Err(e) = staged {
        ops::abort_upload(pool, user, plan).await;
        return Err(e);
    }
    ops::commit_upload(pool, storage, user, plan, size).await
}
pub(super) async fn save(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    revision: Option<&str>,
    data: Vec<u8>,
) -> AppResult<String> {
    let (data, _, rev) = checked(data).await?;
    publish(state, user, Kind::Workspace, path, revision, &data).await?;
    Ok(rev)
}
async fn publish(
    state: &AppState,
    user: &AuthUser,
    kind: Kind,
    path: &str,
    revision: Option<&str>,
    data: &[u8],
) -> AppResult<()> {
    let entry = store(kind, &state.db, &state.storage, user, path, revision, data).await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        user,
        "upload",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    Ok(())
}

pub(super) fn check_sketch(source: &str) -> AppResult<()> {
    check_text(Kind::Source, source)
}

fn check_text(kind: Kind, text: &str) -> AppResult<()> {
    if text.len() as u64 > kind.limit() {
        return Err(kind.too_large());
    }
    if text.contains('\0') {
        return Err(AppError::bad_request("Source must not contain NUL bytes"));
    }
    if matches!(kind, Kind::Circuit)
        && !serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.is_object())
    {
        return Err(AppError::bad_request("This is not a circuit project"));
    }
    Ok(())
}

pub(super) async fn load_source(
    state: &AppState,
    user: &AuthUser,
    path: &str,
) -> AppResult<(String, String)> {
    let kind = Kind::text(path);
    let data = read(kind, &state.db, &state.storage, user, path).await?;
    let source =
        String::from_utf8(data).map_err(|_| AppError::bad_request("Source must be UTF-8"))?;
    check_text(kind, &source)?;
    let rev = revision(source.as_bytes());
    Ok((source, rev))
}

pub(super) async fn save_source(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    expected: Option<&str>,
    source: &str,
) -> AppResult<String> {
    let kind = Kind::text(path);
    check_text(kind, source)?;
    publish(state, user, kind, path, expected, source.as_bytes()).await?;
    Ok(revision(source.as_bytes()))
}

pub(super) async fn compiled(data: Vec<u8>, board: super::Board) -> AppResult<Vec<u8>> {
    let invalid =
        || AppError::unavailable("Invalid compiled workspace from RAST Circuit Studio worker");
    tokio::task::spawn_blocking(move || {
        let model = inspect(&data).map_err(|_| invalid())?;
        if super::Board::from_model(model) != Some(board) {
            return Err(invalid());
        }
        // A template without its board's flash is not a compiled sketch.
        let dump = match board {
            super::Board::Classic => "picsimlab_workspace/mdump_ESP32_DevKitC_ESP32.bin",
            super::Board::C3 => "picsimlab_workspace/mdump_ESP32_C3_DevKitC_02_ESP32-C3.bin",
            super::Board::P4 => return Err(invalid()),
        };
        let mut zip = zip::ZipArchive::new(Cursor::new(&data)).map_err(|_| invalid())?;
        if zip.by_name(dump).map_err(|_| invalid())?.size() != 4 * 1024 * 1024 {
            return Err(invalid());
        }
        Ok(data)
    })
    .await
    .map_err(|_| invalid())?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_and_malformed_files() {
        for p in [
            "foo.pzw",
            "/../foo.pzw",
            "/file.zip",
            "//x.pzw",
            "/a/./b.pzw",
            "/a\\b.pzw",
            "/.pzw",
        ] {
            assert!(Kind::Workspace.parts(p).is_err(), "{p}")
        }
        assert!(Kind::Workspace.parts("/demo/One.PZW").is_ok());
        for p in ["/a.cpp", "/src/main.CPP"] {
            assert!(Kind::Source.parts(p).is_ok(), "{p}");
        }
        for p in ["/a.cpp/child", "/../a.cpp", "/a\\b.cpp"] {
            assert!(Kind::Source.parts(p).is_err(), "{p}");
        }
        assert!(inspect(b"not a zip").is_err());
        assert!(check_sketch(&"x".repeat(MAX_SOURCE)).is_ok());
        assert!(matches!(
            check_sketch(&"x".repeat(MAX_SOURCE + 1)),
            Err(AppError::PayloadTooLarge(_))
        ));
        assert!(matches!(
            check_sketch("ok\0bad"),
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(Kind::text("/My lamp.Circuit"), Kind::Circuit));
        assert!(matches!(Kind::text("/a.circuit/b.cpp"), Kind::Source));
        assert!(Kind::Circuit.parts("/My lamp.Circuit").is_ok());
        for p in ["/.circuit", "/a.json", "/a/../b.circuit"] {
            assert!(Kind::Circuit.parts(p).is_err(), "{p}");
        }
        assert!(check_text(Kind::Circuit, r#"{"format":"rast-circuit"}"#).is_ok());
        for bad in ["", "[]", "{", "text", "{\"a\":\"\0\"}"] {
            assert!(check_text(Kind::Circuit, bad).is_err(), "{bad}");
        }
        let padded = format!("{{}}{}", " ".repeat(MAX_CIRCUIT - 2));
        assert!(check_text(Kind::Circuit, &padded).is_ok());
        assert!(check_text(Kind::Circuit, &(padded + " ")).is_err());
    }
    #[test]
    fn boards_and_unexpected_members() {
        use std::io::Write;
        for (model, want) in [
            ("ESP32_DevKitC", Some("classic")),
            ("ESP32_C3_DevKitC_02", Some("c3")),
            ("other", None),
        ] {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(
                "picsimlab_workspace/picsimlab.ini",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            writeln!(zip, "picsimlab_lab = \"{model}\"").unwrap();
            let bytes = zip.finish().unwrap().into_inner();
            assert_eq!(inspect(&bytes).ok(), want);
        }
    }
    #[test]
    #[ignore = "set CIRCUIT_LAB to a local extracted package's lab directory"]
    fn genuine_archives() {
        let dir = std::path::PathBuf::from(std::env::var_os("CIRCUIT_LAB").unwrap());
        for (name, b) in [
            ("esp32-devkitc.pzw", "classic"),
            ("esp32-c3-devkitc-02.pzw", "c3"),
        ] {
            assert_eq!(inspect(&std::fs::read(dir.join(name)).unwrap()).unwrap(), b)
        }
    }
    #[tokio::test]
    async fn file_station_separates_accounts_and_refuses_stale_saves() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(&crate::storage::tests::test_config(temp.path())).unwrap();
        let pool = crate::db::connect(&temp.path().join("circuit.db"), 2)
            .await
            .unwrap();
        let mut users = Vec::new();
        for (id, name) in [(1, "alice"), (2, "bob")] {
            sqlx::query("INSERT INTO users (id,username,password_hash,role,quota_bytes,created_at,updated_at) VALUES (?,?,'x','user',1000000,1,1)").bind(id).bind(name).execute(&pool).await.unwrap();
            std::fs::create_dir_all(storage.home_dir(name)).unwrap();
            users.push(AuthUser {
                id,
                username: name.into(),
                display_name: name.into(),
                role: crate::auth::Role::User,
                session_id: "test".into(),
                quota_bytes: 1_000_000,
                must_change_password: false,
                visit: None,
            });
        }
        let path = "/test.pzw";
        let a = &users[0];
        let b = &users[1];
        store(Kind::Workspace, &pool, &storage, a, path, None, b"one")
            .await
            .unwrap();
        assert!(read(Kind::Workspace, &pool, &storage, b, path)
            .await
            .is_err());
        store(Kind::Workspace, &pool, &storage, b, path, None, b"two")
            .await
            .unwrap();
        assert!(matches!(
            store(Kind::Workspace, &pool, &storage, a, path, None, b"bad").await,
            Err(AppError::Conflict(_))
        ));
        let r = revision(b"one");
        store(
            Kind::Workspace,
            &pool,
            &storage,
            a,
            path,
            Some(&r),
            b"three",
        )
        .await
        .unwrap();
        assert!(matches!(
            store(Kind::Workspace, &pool, &storage, a, path, Some(&r), b"bad").await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(
            read(Kind::Workspace, &pool, &storage, a, path)
                .await
                .unwrap(),
            b"three"
        );
        assert_eq!(
            read(Kind::Workspace, &pool, &storage, b, path)
                .await
                .unwrap(),
            b"two"
        );
    }
}

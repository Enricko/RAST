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

const MAX: u64 = 16 * 1024 * 1024;
const EXPANDED: u64 = 64 * 1024 * 1024;
// Serialize overlapping Save As operations across accounts on shared folders.
// The critical section covers only committing data, not the emulator RPC.
static COMMIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn invalid() -> AppError {
    AppError::bad_request("Invalid or unsupported ESP32 PICSimLab workspace")
}
fn large() -> AppError {
    AppError::PayloadTooLarge("Circuit Studio accepts .pzw files up to 16 MiB")
}
fn conflict() -> AppError {
    AppError::conflict("Workspace has changed. Reopen it or save a new copy.")
}
fn parts(path: &str) -> AppResult<(&str, &str)> {
    if !path.starts_with('/')
        || path.len() > 2048
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path[1..].split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(invalid());
    }
    let (dir, name) = path.rsplit_once('/').ok_or_else(invalid)?;
    if name.len() <= 4 || !name.to_ascii_lowercase().ends_with(".pzw") {
        return Err(invalid());
    }
    safe_path::validate_new_name(name)?;
    Ok((if dir.is_empty() { "/" } else { dir }, name))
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
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<Vec<u8>> {
    parts(path)?;
    let file = ops::require_file(pool, storage, user, path, Access::Read).await?;
    let meta = tokio::fs::symlink_metadata(&file.physical).await?;
    if meta.len() > MAX {
        return Err(large());
    }
    let fd = safe_path::open_read_no_follow_async(&file.physical).await?;
    safe_path::verify_same_inode(&fd.metadata().await?, &meta)?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    fd.take(MAX + 1).read_to_end(&mut data).await?;
    if data.len() as u64 > MAX {
        return Err(large());
    }
    Ok(data)
}
pub(super) async fn load(
    state: &AppState,
    user: &AuthUser,
    path: &str,
) -> AppResult<(Vec<u8>, String, String)> {
    checked(read(&state.db, &state.storage, user, path).await?).await
}
pub(super) async fn check_revision(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    expected: &str,
) -> AppResult<()> {
    let data = read(&state.db, &state.storage, user, path)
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
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    expected: Option<&str>,
    data: &[u8],
) -> AppResult<ops::EntryDto> {
    let (dir, name) = parts(path)?;
    let _lock = COMMIT.lock().await;
    let size = data.len() as u64;
    let mut plan =
        ops::plan_upload(pool, storage, user, dir, name, expected.is_some(), size).await?;
    let staged = async {
        plan.file.write_all(data).await?;
        plan.file.flush().await?;
        if let Some(want) = expected {
            let prev = read(pool, storage, user, path).await.map_err(|e| match e {
                AppError::NotFound(_) => conflict(),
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
    let entry = store(&state.db, &state.storage, user, path, revision, &data).await?;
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
    Ok(rev)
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
            assert!(parts(p).is_err(), "{p}")
        }
        assert!(parts("/demo/One.PZW").is_ok());
        assert!(inspect(b"not a zip").is_err());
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
            });
        }
        let path = "/test.pzw";
        let a = &users[0];
        let b = &users[1];
        store(&pool, &storage, a, path, None, b"one").await.unwrap();
        assert!(read(&pool, &storage, b, path).await.is_err());
        store(&pool, &storage, b, path, None, b"two").await.unwrap();
        assert!(matches!(
            store(&pool, &storage, a, path, None, b"bad").await,
            Err(AppError::Conflict(_))
        ));
        let r = revision(b"one");
        store(&pool, &storage, a, path, Some(&r), b"three")
            .await
            .unwrap();
        assert!(matches!(
            store(&pool, &storage, a, path, Some(&r), b"bad").await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(read(&pool, &storage, a, path).await.unwrap(), b"three");
        assert_eq!(read(&pool, &storage, b, path).await.unwrap(), b"two");
    }
}

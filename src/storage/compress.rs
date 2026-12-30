//! "Compress to zip" in File Station: the chosen files and folders packed
//! into a new archive next to them, as a job.
//!
//! What goes in is walked and opened as for a zip download
//! ([`crate::storage::zipstream`]): links and special files stay out. The
//! archive is written under a temporary name that no listing shows and gets
//! its own once it is complete, never the name of something that is there.
//! An archive that outgrows the account's free quota is stopped on the way.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    events::EventBus,
    jobs::JobContext,
    realtime,
    storage::{
        extract, quota, safe_path, transfer, zipstream, Access, ResolvedPath, Storage,
        MAX_BATCH_PATHS, TEMP_PREFIX,
    },
};

/// The largest archive one job makes.
const MAX_ZIP_BYTES: u64 = 1 << 40;

/// A checked request: what goes in, the folder the archive goes to, and the
/// name it gets if that is free.
#[derive(Debug)]
pub struct CompressPlan {
    sources: Vec<zipstream::ArchiveSource>,
    dest: ResolvedPath,
    name: String,
}

impl CompressPlan {
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Check a request before the job is queued (and again when it runs). The
/// archive goes to the folder of the first item, which must be writable.
pub async fn plan(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
) -> AppResult<CompressPlan> {
    if paths.is_empty() {
        return Err(AppError::bad_request("at least one path is required"));
    }
    if paths.len() > MAX_BATCH_PATHS {
        return Err(AppError::bad_request(format!(
            "at most {MAX_BATCH_PATHS} items per operation"
        )));
    }
    let mut items: Vec<ResolvedPath> = Vec::with_capacity(paths.len());
    for path in paths {
        let item = storage.resolve(pool, user, path, Access::Read).await?;
        if item.is_storage_root() {
            return Err(AppError::bad_request(
                "choose files and folders inside this place, not all of it",
            ));
        }
        items.push(item);
    }
    let first = &items[0];
    let parent = first
        .logical
        .parent()
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let dest = storage
        .resolve_logical(pool, user, &parent, Access::Write)
        .await?;
    let base = match items.as_slice() {
        [folder] if folder.physical.is_dir() => folder.name().to_string(),
        // "report.txt" becomes "report.zip", as on Windows.
        [file] => match file.name().rfind('.') {
            Some(dot) if dot > 0 => file.name()[..dot].to_string(),
            _ => file.name().to_string(),
        },
        _ => match dest.logical.name() {
            Some(folder) => folder.to_string(),
            None => "Files".to_string(),
        },
    };
    let name = format!("{base}.zip");
    safe_path::validate_new_name(&name)?;
    Ok(CompressPlan {
        sources: items
            .into_iter()
            .map(|item| zipstream::ArchiveSource {
                name: item.name().to_string(),
                physical: item.physical,
                root: item.root_physical,
            })
            .collect(),
        dest,
        name,
    })
}

/// Counts what is written and stops at `most`.
struct Bounded<W> {
    out: W,
    written: u64,
    most: u64,
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.out.write(bytes)?;
        self.written += n as u64;
        if self.written > self.most {
            return Err(io::ErrorKind::QuotaExceeded.into());
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Background body of `POST /api/files/compress`.
pub async fn run_job(
    ctx: JobContext,
    pool: SqlitePool,
    storage: Storage,
    events: EventBus,
    actor: AuthUser,
    paths: Vec<String>,
) -> AppResult<Value> {
    let mut affected = Vec::new();
    let outcome = job_inner(&ctx, &pool, &storage, &actor, &paths, &mut affected).await;
    realtime::publish_commit(&events, &pool, &actor, "compress", &affected, None, true).await;
    let (ok, detail) = match &outcome {
        Ok(value) => (true, value.to_string()),
        Err(error) => (false, error.public_message()),
    };
    transfer::audit_job(&pool, "file.compress", &actor, &ctx.id, &paths, ok, detail).await;
    outcome
}

async fn job_inner(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    let actor = transfer::revalidate_actor(pool, user).await?;
    let CompressPlan {
        sources,
        dest,
        name,
    } = plan(pool, storage, &actor, paths).await?;
    let most = if dest.in_home {
        let info = quota::info(pool, actor.id).await?;
        if info.is_unlimited() {
            MAX_ZIP_BYTES
        } else {
            u64::try_from(info.free_bytes()).unwrap_or(0)
        }
    } else {
        MAX_ZIP_BYTES
    };
    let staged = dest
        .physical
        .join(format!("{TEMP_PREFIX}zip-{}", Uuid::new_v4().simple()));
    let read = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let mut writing = {
        let (staged, cancel) = (staged.clone(), ctx.cancel_flag());
        let (read, total) = (read.clone(), total.clone());
        tokio::task::spawn_blocking(move || {
            let plan = zipstream::plan_blocking(&sources)?;
            total.store(plan.bytes, Ordering::Relaxed);
            let size = write_blocking(&plan, &staged, most, &read, &|| {
                cancel.load(Ordering::Relaxed)
            })?;
            Ok::<_, AppError>((plan.files, size))
        })
    };
    let label = format!("Making {name}");
    let written = loop {
        tokio::select! {
            joined = &mut writing => break joined.map_err(AppError::from).and_then(|r| r),
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                let (done, all) = (read.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
                ctx.progress(done, all, &label).await;
            }
        }
    };
    let placed = match written {
        Ok((files, size)) => place(pool, &actor, &dest, &staged, &name, size)
            .await
            .map(|name| (files, size, name)),
        Err(error) => Err(error),
    };
    let (files, size, name) = match placed {
        Ok(done) => done,
        Err(error) => {
            let _ = transfer::remove_path(&staged).await;
            return Err(error);
        }
    };
    let path = dest.logical.child(&name)?.as_string();
    affected.push(path.clone());
    Ok(json!({ "path": path, "name": name, "files": files, "bytes": size }))
}

/// Give the finished archive its name and count it against the quota.
async fn place(
    pool: &SqlitePool,
    user: &AuthUser,
    dest: &ResolvedPath,
    staged: &Path,
    name: &str,
    size: u64,
) -> AppResult<String> {
    let bytes = i64::try_from(size).unwrap_or(i64::MAX);
    if dest.in_home && !quota::reserve(pool, user.id, bytes).await? {
        return Err(AppError::PayloadTooLarge("storage quota exceeded"));
    }
    let named: AppResult<String> = {
        let (staged, dir, name) = (
            staged.to_path_buf(),
            dest.physical.clone(),
            name.to_string(),
        );
        tokio::task::spawn_blocking(move || name_blocking(&staged, &dir, &name))
            .await
            .map_err(AppError::from)
            .and_then(|r| r)
    };
    if dest.in_home {
        match &named {
            Ok(_) => quota::commit(pool, user.id, bytes, bytes).await?,
            Err(_) => quota::rollback(pool, user.id, bytes).await?,
        }
    }
    named
}

/// Move `staged` to `name` in `dir`, or to the next free one. A link fails on
/// a name that is taken, where a rename would replace what has it.
fn name_blocking(staged: &Path, dir: &Path, name: &str) -> AppResult<String> {
    for _ in 0..100 {
        let free = extract::free_name(dir, name)?;
        match fs::hard_link(staged, dir.join(&free)) {
            Ok(()) => {
                fs::remove_file(staged)?;
                return Ok(free);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            // A filesystem without hard links.
            Err(_) => {
                fs::rename(staged, dir.join(&free))?;
                return Ok(free);
            }
        }
    }
    Err(AppError::conflict(format!("no free name for \"{name}\"")))
}

/// Write the archive to `path`, a new file. Returns its size.
fn write_blocking(
    plan: &zipstream::ArchivePlan,
    path: &PathBuf,
    most: u64,
    read: &AtomicU64,
    cancelled: &dyn Fn() -> bool,
) -> AppResult<u64> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut out = Bounded {
        out: io::BufWriter::with_capacity(256 * 1024, file),
        written: 0,
        most,
    };
    zipstream::write_zip_counted(plan, &mut out, cancelled, read)
        .and_then(|()| out.flush())
        .map_err(|error| match error.kind() {
            io::ErrorKind::Interrupted => AppError::Cancelled,
            io::ErrorKind::QuotaExceeded => AppError::PayloadTooLarge("storage quota exceeded"),
            io::ErrorKind::StorageFull => AppError::internal("not enough disk space on the server"),
            _ => error.into(),
        })?;
    Ok(out.written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Role,
        db,
        jobs::{JobManager, JobSpec},
    };

    struct Ctx {
        _dir: tempfile::TempDir,
        storage: Storage,
        pool: SqlitePool,
        user: AuthUser,
    }

    async fn setup(quota: i64) -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::storage::tests::test_config(dir.path());
        let storage = Storage::new(&cfg).unwrap();
        let pool = db::connect(&dir.path().join("zip.db"), 4).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'user', ?, 1, 1)",
        )
        .bind(quota)
        .execute(&pool)
        .await
        .unwrap();
        fs::create_dir_all(storage.home_dir("alice")).unwrap();
        Ctx {
            _dir: dir,
            storage,
            pool,
            user: AuthUser {
                id: 1,
                username: "alice".into(),
                display_name: "Alice".into(),
                role: Role::User,
                session_id: "test".into(),
                quota_bytes: quota,
                must_change_password: false,
                visit: None,
            },
        }
    }

    async fn compress(ctx: &Ctx, paths: &[&str]) -> Value {
        let events = EventBus::new();
        let manager = JobManager::new(ctx.pool.clone(), events.clone(), 2);
        let (pool, storage, user) = (ctx.pool.clone(), ctx.storage.clone(), ctx.user.clone());
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        let id = manager
            .submit(JobSpec::new("file.compress", move |job| async move {
                run_job(job, pool, storage, events, user, paths).await
            }))
            .await
            .unwrap();
        transfer::wait_for_job(&ctx.pool, &id).await.unwrap()
    }

    fn names(path: &Path) -> Vec<String> {
        let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        let mut names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        names.sort();
        names
    }

    fn leftovers(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(TEMP_PREFIX))
            .count()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_folder_becomes_an_archive_beside_it() {
        let ctx = setup(10_000_000).await;
        let home = ctx.storage.home_dir("alice");
        fs::create_dir_all(home.join("trip/day 1")).unwrap();
        fs::write(home.join("trip/day 1/a.jpg"), vec![1u8; 5000]).unwrap();
        fs::write(home.join("trip/notes.txt"), "x".repeat(9000)).unwrap();
        fs::write(home.join("secret.txt"), b"outside").unwrap();
        std::os::unix::fs::symlink(home.join("secret.txt"), home.join("trip/link.txt")).unwrap();

        let job = compress(&ctx, &["/trip"]).await;
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(job["result"]["path"], "/trip.zip");
        assert_eq!(
            names(&home.join("trip.zip")),
            ["trip/", "trip/day 1/", "trip/day 1/a.jpg", "trip/notes.txt"]
        );
        // It counts against the quota with the size it has.
        let size = fs::metadata(home.join("trip.zip")).unwrap().len() as i64;
        let info = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!(info.used_bytes, size);
        assert_eq!(info.free_bytes(), 10_000_000 - size);

        // Again: the first one stays, and this one gets a number.
        let job = compress(&ctx, &["/trip"]).await;
        assert_eq!(job["result"]["path"], "/trip (2).zip", "{job}");
        assert_eq!(leftovers(&home), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn several_items_are_named_after_their_folder() {
        let ctx = setup(0).await;
        let home = ctx.storage.home_dir("alice");
        fs::create_dir_all(home.join("Work")).unwrap();
        for name in ["a.txt", "b.txt"] {
            fs::write(home.join("Work").join(name), name).unwrap();
        }
        let job = compress(&ctx, &["/Work/a.txt", "/Work/b.txt"]).await;
        assert_eq!(job["result"]["path"], "/Work/Work.zip", "{job}");
        assert_eq!(names(&home.join("Work/Work.zip")), ["a.txt", "b.txt"]);
        let job = compress(&ctx, &["/Work/a.txt"]).await;
        assert_eq!(job["result"]["path"], "/Work/a.zip", "{job}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_full_quota_stops_it_and_leaves_nothing() {
        let ctx = setup(4_000).await;
        let home = ctx.storage.home_dir("alice");
        // Stored, not packed: as large in the archive.
        fs::write(home.join("photo.jpg"), vec![9u8; 200_000]).unwrap();
        let job = compress(&ctx, &["/photo.jpg"]).await;
        assert_eq!(job["status"], "failed", "{job}");
        assert!(job["error"].to_string().contains("quota"), "{job}");
        assert!(!home.join("photo.zip").exists());
        assert_eq!(leftovers(&home), 0);
        let info = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!((info.used_bytes, info.free_bytes()), (0, 4_000));
    }

    #[tokio::test]
    async fn only_what_one_may_read_goes_where_one_may_write() {
        let ctx = setup(0).await;
        for paths in [&["/"][..], &["/../x"], &["/missing.txt"], &[]] {
            let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
            assert!(plan(&ctx.pool, &ctx.storage, &ctx.user, &paths)
                .await
                .is_err());
        }
    }
}

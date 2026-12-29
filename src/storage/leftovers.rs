//! What RAST began and never finished.
//!
//! An upload, a copy, a zip and an unpacked archive are written beside their
//! place under a hidden name ([`TEMP_PREFIX`] and a random id) and get their
//! own name once they are complete. RAST removes them when that fails. Ended
//! in the middle (a restart while an upload runs, a power cut), it leaves
//! them: hidden from File Station and left out of the quota, so nobody would
//! ever find them. Backups and restores leave their work in
//! `<data_dir>/tmp` the same way.
//!
//! [`spawn`] looks for them a while after RAST's start, a day later and then
//! once a week, on a thread that gives way to everything else, and removes
//! those that nothing has touched for a day.

use std::{
    fs, io,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use uuid::Uuid;

use crate::{
    config::Config,
    storage::{Storage, TEMP_PREFIX},
};

/// Whoever writes to a file changes it all the time: untouched for this
/// long, nobody does.
const UNTOUCHED: Duration = Duration::from_secs(24 * 3600);
/// After RAST's start, once browsers and apps have what they need; and when
/// what this start cut off has rested for long enough.
const FIRST: [Duration; 2] = [
    Duration::from_secs(15 * 60),
    Duration::from_secs(UNTOUCHED.as_secs() + 3600),
];
const EVERY: Duration = Duration::from_secs(7 * 24 * 3600);

/// What one look removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub items: usize,
    pub bytes: u64,
}

pub fn spawn(storage: Arc<Storage>, config: Arc<Config>) {
    tokio::spawn(async move {
        let mut waits = FIRST.into_iter();
        loop {
            tokio::time::sleep(waits.next().unwrap_or(EVERY)).await;
            let (storage, config) = (storage.clone(), config.clone());
            let looked = std::thread::Builder::new()
                .name("rast-leftovers".into())
                .spawn(move || {
                    crate::quiet::give_way();
                    let removed = sweep(&storage, &config.data_dir.join("tmp"), UNTOUCHED);
                    if removed.items > 0 {
                        tracing::info!(
                            items = removed.items,
                            bytes = removed.bytes,
                            "removed unfinished files that were left behind"
                        );
                    }
                });
            if let Err(error) = looked {
                tracing::warn!(%error, "cannot look for unfinished files");
            }
        }
    });
}

/// Remove what was left behind in the storage folders and in RAST's own
/// folder for temporary files.
pub fn sweep(storage: &Storage, tmp: &Path, untouched: Duration) -> Removed {
    let mut removed = Removed::default();
    let since = SystemTime::now()
        .checked_sub(untouched)
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX));
    for root in [
        &storage.homes_root,
        &storage.shared_root,
        &storage.trash_root,
    ] {
        let mut walk = walkdir::WalkDir::new(root).follow_links(false).into_iter();
        while let Some(entry) = walk.next() {
            let Ok(entry) = entry else { continue };
            if !entry.file_name().to_str().is_some_and(is_unfinished) {
                continue;
            }
            if entry.file_type().is_dir() {
                walk.skip_current_dir();
            }
            remove_untouched(entry.path(), since, &mut removed);
        }
    }
    for entry in fs::read_dir(tmp).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_backup_work) {
            remove_untouched(&entry.path(), since, &mut removed);
        }
    }
    removed
}

/// A name RAST gives what it has not finished. Only these: something else
/// with the same beginning belongs to whoever named it.
fn is_unfinished(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX).is_some_and(|rest| {
        let id = ["zip-", "extract-"]
            .iter()
            .find_map(|kind| rest.strip_prefix(kind))
            .unwrap_or(rest);
        Uuid::try_parse(id).is_ok()
    })
}

/// A name that backups and restores give their work (`crate::backup`).
fn is_backup_work(name: &str) -> bool {
    // The lock file of RAST 0.15 and older.
    name == "backup.lock"
        || ["backup-", "restore-system-", "restore-", "s3-restore-"]
            .iter()
            .find_map(|kind| name.strip_prefix(kind))
            .is_some_and(|rest| {
                Uuid::try_parse(rest.strip_suffix(".tar.gz").unwrap_or(rest)).is_ok()
            })
}

/// Remove the file or folder unless something in it changed after `since`
/// (seconds since 1970).
fn remove_untouched(path: &Path, since: i64, removed: &mut Removed) {
    let mut bytes = 0;
    for entry in walkdir::WalkDir::new(path).follow_links(false) {
        // Gone or unreadable: finished meanwhile, or not RAST's.
        let Ok(meta) = entry
            .map_err(io::Error::from)
            .and_then(|e| e.metadata().map_err(io::Error::from))
        else {
            return;
        };
        if last_change(&meta) > since {
            return;
        }
        if meta.is_file() {
            bytes += meta.len();
        }
    }
    let gone = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match gone {
        Ok(()) => {
            removed.items += 1;
            removed.bytes += bytes;
        }
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "an unfinished file stays");
        }
    }
}

/// When the file last changed, in seconds since 1970. The file system keeps
/// this time by itself; the modification time comes with a copied file.
fn last_change(meta: &fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::ctime(meta)
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(i64::MAX, |time| {
                i64::try_from(time.as_secs()).unwrap_or(i64::MAX)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: impl AsRef<Path>, bytes: usize) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7; bytes]).unwrap();
    }

    #[test]
    fn only_names_rast_gives_count() {
        let id = Uuid::new_v4();
        for name in [
            format!("{TEMP_PREFIX}{id}"),
            format!("{TEMP_PREFIX}zip-{}", id.simple()),
            format!("{TEMP_PREFIX}extract-{}", id.simple()),
        ] {
            assert!(is_unfinished(&name), "{name}");
        }
        for name in [
            TEMP_PREFIX,
            ".rast-tmp-notes",
            ".rast-tmp-zip-",
            ".rast-tmp-other-0d9a3f0e0b0a4c0f8a3b5c1d2e3f4a5b",
            "holiday.jpg",
            "0d9a3f0e-0b0a-4c0f-8a3b-5c1d2e3f4a5b",
        ] {
            assert!(!is_unfinished(name), "{name}");
        }
        for name in [
            "backup.lock".to_string(),
            format!("backup-{id}"),
            format!("restore-{id}"),
            format!("restore-system-{id}"),
            format!("s3-restore-{id}.tar.gz"),
        ] {
            assert!(is_backup_work(&name), "{name}");
        }
        for name in ["uploads", "backup-mine", "restore-", "rast.db"] {
            assert!(!is_backup_work(name), "{name}");
        }
    }

    #[test]
    fn removes_what_was_left_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::storage::tests::test_config(dir.path());
        let storage = Storage::new(&cfg).unwrap();
        let tmp = cfg.data_dir.join("tmp");
        let part = || format!("{TEMP_PREFIX}{}", Uuid::new_v4());
        let staging = format!("{TEMP_PREFIX}extract-{}", Uuid::new_v4().simple());
        let homes = storage.homes_root.clone();
        let left = [
            homes.join("alice/photos").join(part()),
            storage.shared_root.join("team").join(part()),
            storage.trash_root.join("1").join(part()),
        ];
        for path in &left {
            write(path, 10);
        }
        write(homes.join("alice").join(&staging).join("a/b.txt"), 5);
        write(tmp.join(format!("backup-{}/rast.db", Uuid::new_v4())), 100);
        write(tmp.join("backup.lock"), 13);
        let kept = [
            homes.join("alice/photos/a.jpg"),
            homes.join("alice/.rast-tmp-notes"),
            storage.shared_root.join("team/plan.md"),
            tmp.join("uploads/part"),
        ];
        for path in &kept {
            write(path, 3);
        }

        // Whoever writes them may still be at work.
        assert_eq!(sweep(&storage, &tmp, UNTOUCHED), Removed::default());
        assert!(left.iter().all(|path| path.exists()));

        let removed = sweep(&storage, &tmp, Duration::ZERO);
        assert_eq!((removed.items, removed.bytes), (6, 3 * 10 + 5 + 100 + 13));
        assert!(left.iter().all(|path| !path.exists()));
        assert!(!homes.join("alice").join(&staging).exists());
        assert!(!tmp.join("backup.lock").exists());
        assert!(kept.iter().all(|path| path.exists()));
        assert_eq!(sweep(&storage, &tmp, Duration::ZERO), Removed::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_such_a_name_goes_and_what_it_leads_to_stays() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::storage::tests::test_config(dir.path());
        let storage = Storage::new(&cfg).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        write(elsewhere.join("keep.txt"), 4);
        let home = storage.homes_root.join("alice");
        fs::create_dir_all(&home).unwrap();
        let link = home.join(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join("documents")).unwrap();
        write(
            elsewhere.join(format!("{TEMP_PREFIX}{}", Uuid::new_v4())),
            9,
        );

        let removed = sweep(&storage, &cfg.data_dir.join("tmp"), Duration::ZERO);
        assert_eq!(removed.items, 1);
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 2);
    }
}

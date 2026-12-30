//! What an account notes about files in File Station: color tags and the files
//! it opened last.
//!
//! Both are kept by logical path. A path in Home means another file for every
//! account, a path in a shared folder the same one, so a rename there moves
//! everybody's marks and a rename in Home only its owner's ([`follow`]).

use std::collections::BTreeMap;

use sqlx::{AssertSqlSafe, Row, SqlitePool};

use super::{ops, server, Access, EntryDto, LogicalPath, Storage, MAX_BATCH_PATHS};
use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
};

pub const COLORS: [&str; 7] = ["red", "orange", "yellow", "green", "blue", "purple", "gray"];

/// Tags one account may have.
const MOST_TAGS: i64 = 5_000;
/// Opened files kept for an account, and how many of them are shown.
const RECENTS_KEPT: i64 = 60;
const RECENTS_SHOWN: usize = 24;

const TRASH: &str = "trash:";

/// Where the marks of an item in the recycle bin wait.
pub fn trash_place(trash_id: &str) -> String {
    format!("{TRASH}{trash_id}")
}

/// Whether `path` means the same file for every account.
fn everyones(path: &str) -> bool {
    path.starts_with("/shared/") || path.starts_with(TRASH)
}

/// The marks of `from`, and of everything in it, go to `to`. The file is there
/// already: a failure here is logged and changes nothing about that.
pub async fn follow(pool: &SqlitePool, user_id: i64, from: &str, to: &str) {
    if let Err(error) = try_follow(pool, user_id, from, to).await {
        tracing::warn!(error = %error, "file marks did not follow a file");
    }
}

async fn try_follow(pool: &SqlitePool, user_id: i64, from: &str, to: &str) -> AppResult<()> {
    if from == to || from == "/" {
        return Ok(());
    }
    // A recycle bin's id is nobody else's: whoever marked the item has it back.
    let all = everyones(from) && (everyones(to) || from.starts_with(TRASH));
    let (inside, after) = (format!("{from}/"), format!("{from}0"));
    let mut tx = pool.begin().await?;
    for table in ["file_tags", "file_recents"] {
        let marked: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {table}
             WHERE (path = ?1 OR (path >= ?2 AND path < ?3)) AND (?4 OR user_id = ?5)"
        )))
        .bind(from)
        .bind(&inside)
        .bind(&after)
        .bind(all)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        // Marks of something that had this name before are not this item's.
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {table}
             WHERE (path = ?1 OR (path >= ?2 AND path < ?3)) AND (?4 OR user_id = ?5)"
        )))
        .bind(to)
        .bind(format!("{to}/"))
        .bind(format!("{to}0"))
        .bind(all || everyones(to))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if marked == 0 {
            continue;
        }
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET path = ?6 || substr(path, length(?1) + 1)
             WHERE (path = ?1 OR (path >= ?2 AND path < ?3)) AND (?4 OR user_id = ?5)"
        )))
        .bind(from)
        .bind(&inside)
        .bind(&after)
        .bind(all)
        .bind(user_id)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// An item left the recycle bin for good, and its marks with it.
pub async fn forget_trashed(pool: &SqlitePool, trash_id: &str) {
    let place = trash_place(trash_id);
    for table in ["file_tags", "file_recents"] {
        let gone = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE path = ?1 OR (path >= ?2 AND path < ?3)"
        )))
        .bind(&place)
        .bind(format!("{place}/"))
        .bind(format!("{place}0"))
        .execute(pool)
        .await;
        if let Err(error) = gone {
            tracing::warn!(error = %error, "file marks of a deleted item stay behind");
        }
    }
}

fn known_color(color: &str) -> AppResult<&'static str> {
    COLORS
        .into_iter()
        .find(|known| *known == color)
        .ok_or_else(|| AppError::bad_request("unknown tag color"))
}

/// Every tag of the account: path to colors, in the order of [`COLORS`].
pub async fn tags(pool: &SqlitePool, user_id: i64) -> AppResult<BTreeMap<String, Vec<String>>> {
    let rows = sqlx::query(
        "SELECT path, color FROM file_tags WHERE user_id = ? AND path >= '/' AND path < '0'",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        all.entry(row.get("path"))
            .or_default()
            .push(row.get("color"));
    }
    for colors in all.values_mut() {
        colors.sort_by_key(|color| COLORS.iter().position(|known| known == color));
    }
    Ok(all)
}

/// Put `color` on `paths`, or take it off. Without a color every tag goes.
pub async fn set_tag(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    color: Option<&str>,
    on: bool,
) -> AppResult<()> {
    let color = color.map(known_color).transpose()?;
    if on && color.is_none() {
        return Err(AppError::bad_request("a tag needs a color"));
    }
    if paths.is_empty() || paths.len() > MAX_BATCH_PATHS {
        return Err(AppError::bad_request(format!(
            "choose between 1 and {MAX_BATCH_PATHS} items"
        )));
    }
    if server::involved(paths, None) {
        return Err(AppError::bad_request("Server folders have no tags"));
    }
    let mut logical = Vec::with_capacity(paths.len());
    for path in paths {
        let parsed = LogicalPath::parse(path)?;
        if on {
            storage
                .resolve_logical(pool, user, &parsed, Access::Read)
                .await?;
        }
        logical.push(parsed.as_string());
    }
    let mut tx = pool.begin().await?;
    for path in &logical {
        match (on, color) {
            (true, Some(color)) => {
                sqlx::query(
                    "INSERT OR IGNORE INTO file_tags (user_id, path, color) VALUES (?, ?, ?)",
                )
                .bind(user.id)
                .bind(path)
                .bind(color)
                .execute(&mut *tx)
                .await?;
            }
            _ => {
                sqlx::query(
                    "DELETE FROM file_tags WHERE user_id = ?1 AND path = ?2 AND (?3 IS NULL OR color = ?3)",
                )
                .bind(user.id)
                .bind(path)
                .bind(color)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_tags WHERE user_id = ?")
        .bind(user.id)
        .fetch_one(&mut *tx)
        .await?;
    if on && count > MOST_TAGS {
        return Err(AppError::conflict(format!(
            "An account can have {MOST_TAGS} tags: take some off first"
        )));
    }
    tx.commit().await?;
    Ok(())
}

/// What is at these paths now, for this account. Gone, moved outside RAST or
/// closed to it by now: left out.
async fn still_there(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<Option<EntryDto>> {
    let resolved = match storage.resolve(pool, user, path, Access::Read).await {
        Ok(resolved) => resolved,
        Err(AppError::NotFound(_) | AppError::Forbidden(_) | AppError::BadRequest(_)) => {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    match ops::entry_for_resolved(&resolved).await {
        Ok(entry) => Ok(Some(entry)),
        // Deleted between the two looks.
        Err(AppError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The items with this tag, by path: one page of them, and how many there are.
pub async fn tagged(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    color: &str,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<EntryDto>, i64)> {
    let color = known_color(color)?;
    let paths: Vec<String> = sqlx::query_scalar(
        "SELECT path FROM file_tags
         WHERE user_id = ? AND color = ? AND path >= '/' AND path < '0' ORDER BY path",
    )
    .bind(user.id)
    .bind(color)
    .fetch_all(pool)
    .await?;
    let mut there = Vec::new();
    for path in paths {
        if let Some(entry) = still_there(pool, storage, user, &path).await? {
            there.push(entry);
        }
    }
    let total = there.len() as i64;
    let first = usize::try_from((page - 1).saturating_mul(per_page)).unwrap_or(usize::MAX);
    let some = usize::try_from(per_page).unwrap_or(0);
    Ok((there.into_iter().skip(first).take(some).collect(), total))
}

/// The account opened this file just now.
pub async fn opened(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<()> {
    let resolved = storage.resolve(pool, user, path, Access::Read).await?;
    if tokio::fs::symlink_metadata(&resolved.physical)
        .await?
        .is_dir()
    {
        return Err(AppError::bad_request("only files are kept as recent"));
    }
    sqlx::query(
        "INSERT INTO file_recents (user_id, path, opened_at) VALUES (?, ?, ?)
         ON CONFLICT(user_id, path) DO UPDATE SET opened_at = excluded.opened_at",
    )
    .bind(user.id)
    .bind(resolved.logical.as_string())
    .bind(db::now_ms())
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM file_recents WHERE user_id = ?1 AND path NOT IN
         (SELECT path FROM file_recents WHERE user_id = ?1 ORDER BY opened_at DESC, path LIMIT ?2)",
    )
    .bind(user.id)
    .bind(RECENTS_KEPT)
    .execute(pool)
    .await?;
    Ok(())
}

/// The files opened last, newest first, with when.
pub async fn recents(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
) -> AppResult<Vec<(EntryDto, i64)>> {
    let rows = sqlx::query(
        "SELECT path, opened_at FROM file_recents
         WHERE user_id = ? AND path >= '/' AND path < '0' ORDER BY opened_at DESC, path",
    )
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    let mut list = Vec::new();
    for row in rows {
        if list.len() == RECENTS_SHOWN {
            break;
        }
        let path: String = row.get("path");
        if let Some(entry) = still_there(pool, storage, user, &path).await? {
            list.push((entry, row.get("opened_at")));
        }
    }
    Ok(list)
}

/// Forget one opened file, or all of them.
pub async fn forget_recents(pool: &SqlitePool, user_id: i64, path: Option<&str>) -> AppResult<()> {
    sqlx::query("DELETE FROM file_recents WHERE user_id = ?1 AND (?2 IS NULL OR path = ?2)")
        .bind(user_id)
        .bind(path)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Role,
        storage::{shares, trash},
    };

    struct Ctx {
        _dir: tempfile::TempDir,
        storage: Storage,
        pool: SqlitePool,
        alice: AuthUser,
        bob: AuthUser,
    }

    /// Two accounts, and a shared folder both may change.
    async fn setup() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(&crate::storage::tests::test_config(dir.path())).unwrap();
        let pool = db::connect(&dir.path().join("marks.db"), 4).await.unwrap();
        let user = |id: i64, name: &str| AuthUser {
            id,
            username: name.to_string(),
            display_name: name.to_string(),
            role: Role::User,
            session_id: "test".into(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        };
        for (id, name) in [(1, "alice"), (2, "bob")] {
            sqlx::query(
                "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
                 VALUES (?, ?, 'x', 'user', 1000000, 1, 1)",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
            std::fs::create_dir_all(storage.home_dir(name)).unwrap();
        }
        shares::create(
            &pool,
            &storage,
            &user(1, "alice"),
            serde_json::from_value(serde_json::json!({
                "name": "team",
                "members": [{"userId": 1, "perms": "write"}, {"userId": 2, "perms": "write"}],
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        Ctx {
            _dir: dir,
            storage,
            pool,
            alice: user(1, "alice"),
            bob: user(2, "bob"),
        }
    }

    impl Ctx {
        async fn file(&self, user: &AuthUser, path: &str) {
            let logical = LogicalPath::parse(path).unwrap();
            let root = self
                .storage
                .resolve_root(&self.pool, user, &logical)
                .await
                .unwrap();
            let mut physical = root.physical;
            physical.extend(logical.relative_segments());
            std::fs::create_dir_all(physical.parent().unwrap()).unwrap();
            std::fs::write(physical, b"x").unwrap();
        }

        async fn tag(&self, user: &AuthUser, path: &str, color: &str) {
            let paths = [path.to_string()];
            set_tag(&self.pool, &self.storage, user, &paths, Some(color), true)
                .await
                .unwrap();
        }

        /// "path:color,color path:color"
        async fn has(&self, user: &AuthUser) -> String {
            let tags = tags(&self.pool, user.id).await.unwrap();
            let list: Vec<String> = tags
                .iter()
                .map(|(path, colors)| format!("{path}:{}", colors.join(",")))
                .collect();
            list.join(" ")
        }

        async fn rename(&self, user: &AuthUser, path: &str, name: &str) {
            ops::rename(&self.pool, &self.storage, user, path, name)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn tags_go_on_and_off() {
        let ctx = setup().await;
        ctx.file(&ctx.alice, "/a.txt").await;
        ctx.file(&ctx.alice, "/b.txt").await;
        ctx.tag(&ctx.alice, "/a.txt", "blue").await;
        ctx.tag(&ctx.alice, "/a.txt", "red").await;
        ctx.tag(&ctx.alice, "/a.txt", "red").await;
        ctx.tag(&ctx.alice, "/b.txt", "red").await;
        assert_eq!(ctx.has(&ctx.alice).await, "/a.txt:red,blue /b.txt:red");
        assert_eq!(ctx.has(&ctx.bob).await, "");

        let (items, total) = tagged(&ctx.pool, &ctx.storage, &ctx.alice, "red", 2, 1)
            .await
            .unwrap();
        assert_eq!((items[0].path.as_str(), total), ("/b.txt", 2));

        let both = ["/a.txt".to_string(), "/b.txt".to_string()];
        let off = |color| set_tag(&ctx.pool, &ctx.storage, &ctx.alice, &both, color, false);
        off(Some("red")).await.unwrap();
        assert_eq!(ctx.has(&ctx.alice).await, "/a.txt:blue");
        off(None).await.unwrap();
        assert_eq!(ctx.has(&ctx.alice).await, "");

        let wrong = [("/a.txt", "pink"), ("/gone.txt", "red"), ("/../b", "red")];
        for (path, color) in wrong {
            let paths = [path.to_string()];
            let set = set_tag(
                &ctx.pool,
                &ctx.storage,
                &ctx.alice,
                &paths,
                Some(color),
                true,
            );
            assert!(set.await.is_err(), "{path} {color}");
        }
    }

    #[tokio::test]
    async fn marks_follow_a_rename_with_everything_inside() {
        let ctx = setup().await;
        for path in ["/doc/a.txt", "/doc/in/b.txt", "/doc-two/c.txt", "/doc0"] {
            ctx.file(&ctx.alice, path).await;
            ctx.tag(&ctx.alice, path, "green").await;
        }
        // The same path in Bob's Home is another file.
        ctx.file(&ctx.bob, "/doc/a.txt").await;
        ctx.tag(&ctx.bob, "/doc/a.txt", "gray").await;
        ctx.tag(&ctx.alice, "/doc", "red").await;
        opened(&ctx.pool, &ctx.storage, &ctx.alice, "/doc/in/b.txt")
            .await
            .unwrap();
        ctx.rename(&ctx.alice, "/doc", "Päper").await;
        assert_eq!(
            ctx.has(&ctx.alice).await,
            "/Päper:red /Päper/a.txt:green /Päper/in/b.txt:green /doc-two/c.txt:green /doc0:green"
        );
        assert_eq!(ctx.has(&ctx.bob).await, "/doc/a.txt:gray");
        let recent = recents(&ctx.pool, &ctx.storage, &ctx.alice).await.unwrap();
        assert_eq!(recent[0].0.path, "/Päper/in/b.txt");
    }

    #[tokio::test]
    async fn in_a_shared_folder_everybodys_marks_follow() {
        let ctx = setup().await;
        ctx.file(&ctx.alice, "/shared/team/a.txt").await;
        ctx.tag(&ctx.alice, "/shared/team/a.txt", "red").await;
        ctx.tag(&ctx.bob, "/shared/team/a.txt", "blue").await;
        ctx.rename(&ctx.alice, "/shared/team/a.txt", "b.txt").await;
        assert_eq!(ctx.has(&ctx.alice).await, "/shared/team/b.txt:red");
        assert_eq!(ctx.has(&ctx.bob).await, "/shared/team/b.txt:blue");
    }

    #[tokio::test]
    async fn the_recycle_bin_keeps_tags_until_it_is_emptied() {
        let ctx = setup().await;
        let path = "/shared/team/a.txt";
        ctx.file(&ctx.alice, path).await;
        ctx.tag(&ctx.alice, path, "red").await;
        ctx.tag(&ctx.bob, path, "blue").await;
        let bin = || async {
            let access = Access::Write;
            let there = ctx.storage.resolve(&ctx.pool, &ctx.alice, path, access);
            let there = there.await.unwrap();
            let row = trash::move_to_trash(&ctx.pool, &ctx.storage, &ctx.alice, &there);
            row.await.unwrap().id
        };
        let id = bin().await;
        assert_eq!(ctx.has(&ctx.bob).await, "");
        // A new file with that name has none of them.
        ctx.file(&ctx.alice, path).await;
        assert_eq!(ctx.has(&ctx.alice).await, "");
        ctx.tag(&ctx.bob, path, "gray").await;
        let ids = [id];
        trash::restore(&ctx.pool, &ctx.storage, &ctx.alice, &ids, true)
            .await
            .unwrap();
        assert_eq!(ctx.has(&ctx.alice).await, "/shared/team/a (2).txt:red");
        assert_eq!(
            ctx.has(&ctx.bob).await,
            "/shared/team/a (2).txt:blue /shared/team/a.txt:gray"
        );
        let ids = [bin().await];
        trash::delete_permanent(&ctx.pool, &ctx.storage, &ctx.alice, &ids)
            .await
            .unwrap();
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM file_tags WHERE path LIKE 'trash:%'")
                .fetch_one(&ctx.pool)
                .await
                .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn recent_files_are_the_newest_that_are_still_there() {
        let ctx = setup().await;
        for name in 0..70 {
            let path = format!("/f{name:02}.txt");
            ctx.file(&ctx.alice, &path).await;
            opened(&ctx.pool, &ctx.storage, &ctx.alice, &path)
                .await
                .unwrap();
            // Opened one after the other, also on a clock of milliseconds.
            sqlx::query("UPDATE file_recents SET opened_at = ? WHERE path = ?")
                .bind(i64::from(name))
                .bind(&path)
                .execute(&ctx.pool)
                .await
                .unwrap();
        }
        std::fs::remove_file(ctx.storage.home_dir("alice").join("f69.txt")).unwrap();
        let list = recents(&ctx.pool, &ctx.storage, &ctx.alice).await.unwrap();
        assert_eq!(list.len(), RECENTS_SHOWN);
        assert_eq!(list[0].0.path, "/f68.txt");
        let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_recents")
            .fetch_one(&ctx.pool)
            .await
            .unwrap();
        assert_eq!(kept, RECENTS_KEPT);
        forget_recents(&ctx.pool, 1, Some("/f68.txt"))
            .await
            .unwrap();
        let list = recents(&ctx.pool, &ctx.storage, &ctx.alice).await.unwrap();
        assert_eq!(list[0].0.path, "/f67.txt");
        forget_recents(&ctx.pool, 1, None).await.unwrap();
        assert!(recents(&ctx.pool, &ctx.storage, &ctx.alice)
            .await
            .unwrap()
            .is_empty());
        // A folder is a place, not a recent file.
        std::fs::create_dir(ctx.storage.home_dir("alice").join("dir")).unwrap();
        assert!(opened(&ctx.pool, &ctx.storage, &ctx.alice, "/dir")
            .await
            .is_err());
    }
}

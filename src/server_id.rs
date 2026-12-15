//! The server's ID: a name this RAST server keeps for good. It is made once,
//! at the first start (or the first time something asks for it), and kept in
//! the database's `settings` (key [`SETTING`]), so it stays the same through
//! restarts and updates, and comes back with a restore of the database.
//!
//! A license for an app package (such as RAST Pro) names the server it is for
//! by this ID. It is no secret: administrators see it in Control Panel
//! (System health → Host resources), packages read it as `serverId` in the
//! host API's `/v1/info`, and `rast server-id` prints it. Nothing in RAST
//! checks a license: the package that is licensed does that itself.

use rand::RngCore;
use sqlx::SqlitePool;

use crate::{db::now_ms, error::AppResult};

/// The `settings` row that keeps the ID.
pub const SETTING: &str = "server.id";

/// Crockford's base32: digits and capital letters without I, L, O and U, so
/// that an ID read aloud or typed again comes out the same.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Four groups of five characters: 100 random bits.
const GROUPS: usize = 4;
const GROUP: usize = 5;

/// A new ID, such as `7KQ2M-X9D4R-0BWTF-6HN3C`.
pub fn generate() -> String {
    let mut bytes = [0u8; GROUPS * GROUP];
    rand::rng().fill_bytes(&mut bytes);
    let mut id = String::with_capacity(GROUPS * (GROUP + 1));
    for (i, byte) in bytes.iter().enumerate() {
        if i > 0 && i % GROUP == 0 {
            id.push('-');
        }
        // 256 is a multiple of 32: the low five bits are evenly spread.
        id.push(ALPHABET[usize::from(byte & 31)] as char);
    }
    id
}

/// Whether `id` has the shape [`generate`] gives.
pub fn is_valid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == GROUPS
        && groups
            .iter()
            .all(|group| group.len() == GROUP && group.bytes().all(|b| ALPHABET.contains(&b)))
}

/// The server's ID, made the first time it is asked for. Once kept, it is
/// never made again: two first asks at the same time get the same one.
pub async fn get(pool: &SqlitePool) -> AppResult<String> {
    if let Some(id) = crate::db::get_setting(pool, SETTING)
        .await
        .filter(|id| !id.is_empty())
    {
        return Ok(id);
    }
    sqlx::query("INSERT OR IGNORE INTO settings (key, value, updated_at) VALUES (?, ?, ?)")
        .bind(SETTING)
        .bind(generate())
        .bind(now_ms())
        .execute(pool)
        .await?;
    let id: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_one(pool)
        .await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_id_has_four_groups_of_five() {
        for _ in 0..200 {
            let id = generate();
            assert_eq!(id.len(), 23, "{id}");
            assert!(is_valid(&id), "{id}");
        }
        assert_ne!(generate(), generate());
    }

    #[test]
    fn only_that_shape_is_an_id() {
        assert!(is_valid("7KQ2M-X9D4R-0BWTF-6HN3C"));
        for bad in [
            "",
            "7KQ2M-X9D4R-0BWTF",
            "7KQ2M-X9D4R-0BWTF-6HN3C-AAAAA",
            "7kq2m-x9d4r-0bwtf-6hn3c",
            "7KQ2M-X9D4R-0BWTF-6HN3I",
            "7KQ2MX-9D4R-0BWTF-6HN3C",
            "7KQ2M X9D4R 0BWTF 6HN3C",
        ] {
            assert!(!is_valid(bad), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn the_id_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::connect(&dir.path().join("rast.db"), 2)
            .await
            .unwrap();
        let first = get(&pool).await.unwrap();
        assert!(is_valid(&first), "{first}");
        assert_eq!(get(&pool).await.unwrap(), first);
        // Asked for by two at once, it is still one ID.
        let (a, b) = tokio::join!(get(&pool), get(&pool));
        assert_eq!(a.unwrap(), first);
        assert_eq!(b.unwrap(), first);
        // A restored database brings its own ID back.
        crate::db::set_setting(&pool, SETTING, "AAAAA-BBBBB-CCCCC-DDDDD")
            .await
            .unwrap();
        assert_eq!(get(&pool).await.unwrap(), "AAAAA-BBBBB-CCCCC-DDDDD");
    }
}

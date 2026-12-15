//! What an app's folder holds, in short: a hash of its files' names, sizes
//! and times. RAST deploys an app when someone asks; a package that deploys
//! changed folders by itself (RAST Pro does) asks the host API for this hash
//! (`GET /v1/webapps/{id}/folder`, [`crate::apphost::host_webapps`]) and
//! deploys when it changed and then stayed the same for a while.

use std::path::Path;

use sha2::{Digest, Sha256};

use super::deploy;

/// The most files looked at in a folder.
pub const MAX_FILES: usize = 50_000;

/// The folder's fingerprint, or `None` when it cannot be read whole or holds
/// more than [`MAX_FILES`] files. The folders a deploy makes anew (such as
/// `node_modules`, see [`deploy::left_behind`]) are left out, so a build in
/// the folder does not change it.
pub fn fingerprint(dir: &Path) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut walk = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    let mut count = 0usize;
    while let Some(entry) = walk.next() {
        let entry = entry.ok()?;
        let relative = entry.path().strip_prefix(dir).ok()?;
        if entry.file_type().is_dir() && deploy::left_behind(dir, relative) {
            walk.skip_current_dir();
            continue;
        }
        count += 1;
        if count > MAX_FILES {
            return None;
        }
        let meta = entry.metadata().ok()?;
        hash.update(relative.as_os_str().as_encoded_bytes());
        hash.update([0]);
        if !meta.is_dir() {
            hash.update(meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified() {
                let since = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                hash.update(since.as_nanos().to_le_bytes());
            }
        }
    }
    Some(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_change_changes_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(dir.path().join("index.js"), "one").unwrap();
        let first = fingerprint(dir.path()).unwrap();
        assert_eq!(fingerprint(dir.path()).unwrap(), first);
        // What a build makes there does not count.
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::write(dir.path().join("node_modules/x/a.js"), "a").unwrap();
        assert_eq!(fingerprint(dir.path()).unwrap(), first);
        std::fs::write(dir.path().join("index.js"), "two!").unwrap();
        assert_ne!(fingerprint(dir.path()).unwrap(), first);
    }
}

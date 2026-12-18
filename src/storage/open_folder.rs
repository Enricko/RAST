//! A folder held open while RAST works in it.
//!
//! Others can change a folder meanwhile: a web app runs while RAST moves files
//! into its `/data`, and a terminal, VS Code or an app package writes to a
//! home or shared folder while RAST copies it. A path that was checked a
//! moment ago leads elsewhere once one of its folders is replaced by a link.
//!
//! So RAST goes down one folder at a time, never through a link, and keeps it
//! open. What is in it is then named through the open folder
//! ([`OpenFolder::at`]): that is the one that was opened, whatever takes its
//! place. `openat2` does this in one call, but RAST's service does not have it
//! (systemd's `RestrictSUIDSGID`).

use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

use super::safe_path::ResolvedPath;

#[derive(Debug)]
pub struct OpenFolder(File);

impl OpenFolder {
    /// The folder at `path`, whose way there is RAST's own. A link in the
    /// folder's place is refused, as anything else that is not a folder.
    pub fn open(path: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map(Self)
    }

    /// The folder's path while it is open, to list it.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    /// The path of `name` in the folder while it is open: one name, for calls
    /// that do not follow a link in its place.
    pub fn at(&self, name: &OsStr) -> PathBuf {
        debug_assert!(!name.as_encoded_bytes().contains(&b'/'), "{name:?}");
        self.path().join(name)
    }

    /// The folder at `path` in this one, through folders only (see
    /// [`through_a_link`]).
    pub fn down(&self, path: &Path) -> io::Result<Self> {
        self.walk(path, false)
    }

    /// As [`Self::down`], making the folders that are not there yet.
    pub fn make_down(&self, path: &Path) -> io::Result<Self> {
        self.walk(path, true)
    }

    /// The folder that `path` leads to now, through links that stay in this
    /// one.
    pub fn follow(&self, path: &Path) -> io::Result<Self> {
        let here = std::fs::canonicalize(self.path())?;
        let there = std::fs::canonicalize(self.path().join(path))?;
        self.down(there.strip_prefix(&here).map_err(io::Error::other)?)
    }

    fn walk(&self, path: &Path, make: bool) -> io::Result<Self> {
        let mut folder = Self(self.0.try_clone()?);
        for part in path.components() {
            let Component::Normal(name) = part else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            let next = folder.at(name);
            let opened = match Self::open(&next) {
                Err(error) if make && error.kind() == io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&next) {
                        // Made by someone else meanwhile: looked at as it is.
                        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                            return Err(error)
                        }
                        _ => Self::open(&next),
                    }
                }
                opened => opened,
            };
            folder = opened?;
        }
        Ok(folder)
    }
}

impl ResolvedPath {
    /// The folder, opened from its storage root down.
    pub fn open_folder(&self) -> io::Result<OpenFolder> {
        let inside = self
            .physical
            .strip_prefix(&self.root_physical)
            .map_err(io::Error::other)?;
        OpenFolder::open(&self.root_physical)?.down(inside)
    }
}

/// Whether a folder was refused for being a link, or anything else that is
/// not a folder.
pub fn through_a_link(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::symlink},
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread::JoinHandle,
    };

    /// Someone who keeps swapping two names in a folder, until dropped.
    pub(crate) struct Swapping {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Swapping {
        pub(crate) fn start(one: &Path, other: &Path) -> Self {
            let name = |path: &Path| CString::new(path.as_os_str().as_bytes()).unwrap();
            let (one, other) = (name(one), name(other));
            let swap = move || {
                // SAFETY: two NUL terminated paths.
                let done = unsafe {
                    libc::renameat2(
                        libc::AT_FDCWD,
                        one.as_ptr(),
                        libc::AT_FDCWD,
                        other.as_ptr(),
                        libc::RENAME_EXCHANGE,
                    )
                };
                assert_eq!(done, 0, "{}", io::Error::last_os_error());
            };
            swap();
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let thread = std::thread::spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    swap();
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Swapping {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let ended = self.thread.take().map(JoinHandle::join);
            if !std::thread::panicking() {
                assert!(matches!(ended, Some(Ok(()))), "the swapping stopped early");
            }
        }
    }

    #[test]
    fn an_open_folder_stays_the_one_that_was_opened() {
        let dir = tempfile::tempdir().unwrap();
        let (own, away) = (dir.path().join("own"), dir.path().join("away"));
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&away).unwrap();
        let open = OpenFolder::open(&own).unwrap();
        let moved = dir.path().join("moved");
        std::fs::rename(&own, &moved).unwrap();
        symlink(&away, &own).unwrap();
        std::fs::write(open.at(OsStr::new("a")), "a").unwrap();
        assert!(moved.join("a").is_file());
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(open.path()).unwrap().count(), 1);
        assert!(through_a_link(&OpenFolder::open(&own).unwrap_err()));
    }

    #[test]
    fn the_way_down_is_through_folders_only() {
        let dir = tempfile::tempdir().unwrap();
        let (root, away) = (dir.path().join("root"), dir.path().join("away"));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(away.join("b")).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        symlink(&away, root.join("link")).unwrap();
        let open = OpenFolder::open(&root).unwrap();
        assert!(open.down(Path::new("a/b")).is_ok());
        assert!(open.down(Path::new("")).is_ok());
        for path in ["link", "link/b", "link/new", "file", "file/b"] {
            for refused in [open.down(Path::new(path)), open.make_down(Path::new(path))] {
                assert!(through_a_link(&refused.unwrap_err()), "{path}");
            }
        }
        for path in ["..", "a/../..", "/etc"] {
            let refused = open.make_down(Path::new(path)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{path}");
        }
        symlink("a", root.join("inside")).unwrap();
        assert!(open.follow(Path::new("inside/b")).is_ok());
        assert!(open.follow(Path::new("")).is_ok());
        assert!(open.follow(Path::new("link/b")).is_err());
        let missing = open.down(Path::new("a/new")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        open.make_down(Path::new("a/new/deep")).unwrap();
        assert!(root.join("a/new/deep").is_dir());
        assert!(std::fs::symlink_metadata(away.join("new")).is_err());
    }
}

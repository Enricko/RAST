//! A socket of RAST's own that passes each connection on to a MySQL server.
//!
//! What runs in a container never gets the server's socket itself: a server
//! makes it anew at each of its starts, and the folder it is in may hold
//! more than a socket. It gets this one, which stays while the server comes
//! and goes, and is gone, with the connections through it, when RAST closes
//! it.

use std::{
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::{
    net::{UnixListener, UnixStream},
    task::{AbortHandle, JoinSet},
};

/// Where the connections go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The server's own MySQL, wherever it listens at that moment.
    Server,
    /// An account's own server: its socket in the home folder.
    Socket(PathBuf),
}

impl Target {
    async fn connect(&self) -> io::Result<UnixStream> {
        match self {
            Self::Server => super::connect().await,
            Self::Socket(path) => {
                let at = Address::of(path)?;
                UnixStream::connect(at.path()).await
            }
        }
    }

    /// Connections through one socket at once. The server's own MySQL takes
    /// 151 unless its settings say more, and others need some of them.
    fn most(&self) -> usize {
        match self {
            Self::Server => 64,
            Self::Socket(_) => 128,
        }
    }
}

/// A socket's path as the system takes it. Its address holds 107 bytes, and
/// RAST's data or storage may be further down: a longer one is named by its
/// folder, which is held open meanwhile.
pub struct Address {
    path: PathBuf,
    _folder: Option<std::fs::File>,
}

impl Address {
    #[cfg(target_os = "linux")]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let (true, Some(folder), Some(name)) = (
            path.as_os_str().len() > 107,
            path.parent(),
            path.file_name(),
        ) else {
            return Ok(Self::as_it_is(path));
        };
        let folder = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
            .open(folder)?;
        Ok(Self {
            path: PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd())).join(name),
            _folder: Some(folder),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn of(path: &Path) -> io::Result<Self> {
        Ok(Self::as_it_is(path))
    }

    fn as_it_is(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            _folder: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// An open socket; dropping it closes it.
#[derive(Debug)]
pub struct Relay {
    path: PathBuf,
    task: AbortHandle,
}

impl Relay {
    /// Answer at `path`, in place of what an earlier run of RAST left there.
    /// Its folder is made when it is not there (`folder_mode`).
    pub fn open(path: &Path, folder_mode: u32, mode: u32, target: Target) -> io::Result<Self> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(folder_mode)
            .create(dir)?;
        if !std::fs::symlink_metadata(dir)?.file_type().is_dir() {
            return Err(io::Error::other("its folder is not a folder"));
        }
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(Address::of(path)?.path())?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        Ok(Self {
            path: path.to_path_buf(),
            task: tokio::spawn(pass_on(listener, target)).abort_handle(),
        })
    }

    pub fn is_open(&self) -> bool {
        !self.task.is_finished()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn pass_on(listener: UnixListener, target: Target) {
    let slots = Arc::new(tokio::sync::Semaphore::new(target.most()));
    // They end with this task.
    let mut open = JoinSet::new();
    loop {
        let Ok((mut client, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        while open.try_join_next().is_some() {}
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let target = target.clone();
        open.spawn(async move {
            let _slot = slot;
            // MySQL off, or starting again: the client sees its connection end.
            if let Ok(mut server) = target.connect().await {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn each_connection_is_passed_on_until_it_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (front, back) = (dir.path().join("in/app.sock"), dir.path().join("db.sock"));
        let relay = Relay::open(&front, 0o750, 0o660, Target::Socket(back.clone())).unwrap();
        assert!(relay.is_open());
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&front), 0o660);
        assert_eq!(mode(front.parent().unwrap()) & 0o027, 0);

        // No server yet: the app's connection simply ends.
        let mut early = UnixStream::connect(&front).await.unwrap();
        let mut nothing = Vec::new();
        early.read_to_end(&mut nothing).await.unwrap();
        assert!(nothing.is_empty());

        let server = UnixListener::bind(&back).unwrap();
        let served = tokio::spawn(async move {
            let (mut one, _) = server.accept().await.unwrap();
            let mut asked = [0u8; 5];
            one.read_exact(&mut asked).await.unwrap();
            one.write_all(&asked).await.unwrap();
            // Ends when the relay is closed, not before.
            let mut rest = Vec::new();
            one.read_to_end(&mut rest).await.unwrap();
        });
        let mut app = UnixStream::connect(&front).await.unwrap();
        app.write_all(b"hello").await.unwrap();
        let mut answer = [0u8; 5];
        app.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"hello");
        assert!(!served.is_finished());

        // Closed: no one gets in, and who was in is out.
        drop(relay);
        assert!(!front.exists());
        assert!(UnixStream::connect(&front).await.is_err());
        let ended = tokio::time::timeout(Duration::from_secs(5), served).await;
        assert!(ended.is_ok(), "an open connection outlived the relay");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_socket_may_be_far_down() {
        let dir = tempfile::tempdir().unwrap();
        let far = dir.path().join("x".repeat(120));
        std::fs::create_dir(&far).unwrap();
        let (front, back) = (far.join("app.sock"), far.join("db.sock"));
        let server = UnixListener::bind(Address::of(&back).unwrap().path()).unwrap();
        let served = tokio::spawn(async move {
            let (mut one, _) = server.accept().await.unwrap();
            one.write_all(b"hello").await.unwrap();
        });
        let relay = Relay::open(&front, 0o750, 0o660, Target::Socket(back)).unwrap();
        assert!(UnixStream::connect(&front).await.is_err(), "too long");
        let at = Address::of(&front).unwrap();
        let mut app = UnixStream::connect(at.path()).await.unwrap();
        let mut answer = [0u8; 5];
        app.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"hello");
        served.await.unwrap();
        drop(relay);
        assert!(!front.exists());
        // A short one is named as it is.
        let short = Path::new("/run/mysqld/mysqld.sock");
        assert_eq!(Address::of(short).unwrap().path(), short);
    }

    #[tokio::test]
    async fn what_an_earlier_run_left_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let front = dir.path().join("app.sock");
        std::fs::write(&front, b"left over").unwrap();
        let back = Target::Socket(dir.path().join("none.sock"));
        let _relay = Relay::open(&front, 0o750, 0o600, back.clone()).unwrap();
        assert!(UnixStream::connect(&front).await.is_ok());
        // A link in its folder's place is not followed.
        let elsewhere = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
        assert!(Relay::open(&link.join("app.sock"), 0o750, 0o600, back).is_err());
        assert!(!elsewhere.path().join("app.sock").exists());
    }
}

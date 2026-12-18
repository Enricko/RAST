//! A socket of RAST's own that passes each connection on to a MySQL server.
//!
//! What runs in a container never gets the server's socket itself: a server
//! makes it anew at each of its starts, and the folder it is in may hold
//! more than a socket. It gets this one, which stays while the server comes
//! and goes, and is gone, with the connections through it, when RAST closes
//! it.

use std::{
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::{
    net::{UnixListener, UnixStream},
    task::{AbortHandle, JoinSet},
};

use crate::codeserver::program::MYSQL_SOCKET;

/// Where the connections go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The server's own MySQL, wherever it listens at that moment.
    Server,
    /// An account's own server: its socket in this home folder.
    Account(PathBuf),
}

impl Target {
    async fn connect(&self) -> io::Result<UnixStream> {
        match self {
            Self::Server => super::connect().await,
            Self::Account(home) => {
                let at = Address::in_home(home, MYSQL_SOCKET)?;
                UnixStream::connect(at.path()).await
            }
        }
    }

    /// Connections through one socket at once. The server's own MySQL takes
    /// 151 unless its settings say more, and others need some of them.
    fn most(&self) -> usize {
        match self {
            Self::Server => 64,
            Self::Account(_) => 128,
        }
    }
}

/// What an account's MySQL keeps in the home folder, opened without following
/// a link: programs in the account's containers may put one there, to a file
/// or socket that RAST gets to and they do not. It goes down one folder at a
/// time; RAST's service has no `openat2` (systemd's `RestrictSUIDSGID`).
#[cfg(target_os = "linux")]
fn open_in_home(home: &Path, name: &str, flags: i32) -> io::Result<std::fs::File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let open = |path: &Path, flags: i32| {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
    };
    let mut at = open(home, libc::O_PATH | libc::O_DIRECTORY)?;
    let mut parts = Path::new(name).iter().peekable();
    while let Some(part) = parts.next() {
        let flags = match parts.peek() {
            Some(_) => libc::O_PATH | libc::O_DIRECTORY,
            None => flags,
        };
        let path = PathBuf::from(format!("/proc/self/fd/{}", at.as_raw_fd())).join(part);
        at = open(&path, flags | libc::O_NOFOLLOW)?;
    }
    Ok(at)
}

/// The text of a small file there.
pub fn text_in_home(home: &Path, name: &str) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    let file = open_in_home(home, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
    #[cfg(not(target_os = "linux"))]
    let file = std::fs::File::open(home.join(name))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("it is not a file"));
    }
    let mut text = String::new();
    file.take(64 * 1024).read_to_string(&mut text)?;
    Ok(text)
}

/// A socket's path as the system takes it. Its address holds 107 bytes, and
/// RAST's data or storage may be further down: a longer one is named by its
/// folder, which is held open meanwhile.
pub struct Address {
    path: PathBuf,
    _held: Option<std::fs::File>,
}

impl Address {
    /// A socket in an account's home folder (see [`open_in_home`]), named by
    /// itself: what is put in its place from now on is not reached.
    pub fn in_home(home: &Path, name: &str) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        let at = {
            use std::os::fd::AsRawFd;
            let socket = open_in_home(home, name, libc::O_PATH)?;
            Self {
                path: PathBuf::from(format!("/proc/self/fd/{}", socket.as_raw_fd())),
                _held: Some(socket),
            }
        };
        #[cfg(not(target_os = "linux"))]
        let at = Self::as_it_is(&home.join(name));
        let kind = match &at._held {
            Some(socket) => socket.metadata()?.file_type(),
            None => std::fs::symlink_metadata(&at.path)?.file_type(),
        };
        match kind.is_socket() {
            true => Ok(at),
            false => Err(io::Error::other("it is not a socket")),
        }
    }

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
            _held: Some(folder),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn of(path: &Path) -> io::Result<Self> {
        Ok(Self::as_it_is(path))
    }

    fn as_it_is(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            _held: None,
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
    /// The socket file it made (device, inode): another program may put
    /// its own in its place (RAST's server and `rast domains` take turns).
    made: Option<(u64, u64)>,
}

/// The socket file at `path` now (device, inode).
fn file_at(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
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
            made: file_at(path),
        })
    }

    pub fn is_open(&self) -> bool {
        !self.task.is_finished()
    }

    /// Whether its path still leads to it, and not to a socket another
    /// program opened there since.
    pub fn is_at_its_path(&self) -> bool {
        self.made.is_some() && file_at(&self.path) == self.made
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        // Another program's socket in its place stays.
        if self.is_at_its_path() {
            let _ = std::fs::remove_file(&self.path);
        }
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
    #[cfg(target_os = "linux")]
    use crate::codeserver::program::MYSQL_CLIENT_FILE;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Where the MySQL of the account with this home folder listens.
    fn socket_of(home: &Path) -> PathBuf {
        let socket = home.join(MYSQL_SOCKET);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        socket
    }

    #[tokio::test]
    async fn a_relay_that_closes_leaves_the_socket_put_in_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let front = dir.path().join("in/app.sock");
        let target = || Target::Account(dir.path().to_path_buf());
        let first = Relay::open(&front, 0o750, 0o660, target()).unwrap();
        assert!(first.is_at_its_path());
        // The other program opens its own there.
        let second = Relay::open(&front, 0o750, 0o660, target()).unwrap();
        assert!(!first.is_at_its_path());
        assert!(second.is_at_its_path());
        drop(first);
        assert!(front.exists(), "the second relay's socket stays");
        UnixStream::connect(&front).await.unwrap();
        drop(second);
        assert!(!front.exists());
    }

    #[tokio::test]
    async fn each_connection_is_passed_on_until_it_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (front, back) = (dir.path().join("in/app.sock"), socket_of(dir.path()));
        let target = Target::Account(dir.path().to_path_buf());
        let relay = Relay::open(&front, 0o750, 0o660, target).unwrap();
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
        let (front, back) = (far.join("app.sock"), socket_of(&far));
        let server = UnixListener::bind(Address::of(&back).unwrap().path()).unwrap();
        let served = tokio::spawn(async move {
            let (mut one, _) = server.accept().await.unwrap();
            one.write_all(b"hello").await.unwrap();
        });
        let relay = Relay::open(&front, 0o750, 0o660, Target::Account(far)).unwrap();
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

    /// Programs in the account's containers may change the home folder, and
    /// RAST gets to sockets and files that they do not.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn no_link_in_the_home_folder_leads_elsewhere() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        // What the account may not reach: the root helper's socket, say, and
        // another account's password.
        let others = dir.path().join("others");
        std::fs::create_dir(&others).unwrap();
        let helper = UnixListener::bind(others.join("mysqld.sock")).unwrap();
        std::fs::write(others.join("client.cnf"), "[client]\npassword=theirs\n").unwrap();

        let linked = |name: &str, link: &dyn Fn(&Path)| {
            let home = dir.path().join(name);
            let folder = socket_of(&home).parent().unwrap().to_path_buf();
            link(&folder);
            home
        };
        let itself = linked("itself", &|folder| {
            symlink(others.join("mysqld.sock"), folder.join("mysqld.sock")).unwrap();
            symlink(others.join("client.cnf"), folder.join("client.cnf")).unwrap();
        });
        let its_folder = linked("its-folder", &|folder| {
            std::fs::remove_dir(folder).unwrap();
            symlink(&others, folder).unwrap();
        });
        let not_one = linked("not-one", &|folder| {
            std::fs::write(folder.join("mysqld.sock"), "").unwrap();
            std::fs::create_dir(folder.join("client.cnf")).unwrap();
        });
        for home in [itself, its_folder, not_one] {
            assert!(Address::in_home(&home, MYSQL_SOCKET).is_err(), "{home:?}");
            assert!(text_in_home(&home, MYSQL_CLIENT_FILE).is_err(), "{home:?}");
            let front = home.join("app.sock");
            let _relay = Relay::open(&front, 0o750, 0o600, Target::Account(home)).unwrap();
            let mut app = UnixStream::connect(&front).await.unwrap();
            let mut nothing = Vec::new();
            // Closed at once; what the app sends meanwhile reaches no one.
            let _ = app.write_all(b"run this").await;
            let _ = app.read_to_end(&mut nothing).await;
            assert!(nothing.is_empty());
        }
        let reached = tokio::time::timeout(Duration::from_millis(200), helper.accept()).await;
        assert!(reached.is_err(), "a link led to another socket");

        // Its own are used, wherever the home folder itself is.
        let home = dir.path().join("home");
        let own = UnixListener::bind(socket_of(&home)).unwrap();
        std::fs::write(home.join(MYSQL_CLIENT_FILE), "[client]\n").unwrap();
        let moved = dir.path().join("moved");
        symlink(&home, &moved).unwrap();
        let at = Address::in_home(&moved, MYSQL_SOCKET).unwrap();
        let (one, other) = tokio::join!(UnixStream::connect(at.path()), own.accept());
        assert!(one.is_ok() && other.is_ok());
        assert_eq!(
            text_in_home(&moved, MYSQL_CLIENT_FILE).unwrap(),
            "[client]\n"
        );
    }

    #[tokio::test]
    async fn what_an_earlier_run_left_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let front = dir.path().join("app.sock");
        std::fs::write(&front, b"left over").unwrap();
        let back = Target::Account(dir.path().to_path_buf());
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

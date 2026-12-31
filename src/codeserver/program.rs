//! The programs RAST runs for one account in a container of its own, next to
//! its Terminal sandbox: VS Code ([`CODE`]), an Android phone ([`PHONE`]), a
//! MySQL server ([`MYSQL`]), phpMyAdmin ([`PHPMYADMIN`]), RAST DB Studio
//! ([`DB_STUDIO`]) and the server side of RAST Code ([`EDITOR`]). All come
//! from App Center, work on the account's home folder, listen on a Unix
//! socket only and are served by RAST to the signed-in account. What differs
//! is written down here; everything else is shared.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use super::{
    limits::Limits, APP_ID, IDLE_STOP, MAX_RUNNING, PACKAGE_ID, PACKAGE_MOUNT, PROGRAM,
    RECONNECT_GRACE_SECS, SOCKET_MOUNT, SOCKET_NAME, URL_PREFIX, WINDOW_CLOSED_STOP,
};

/// How long a program gets to answer, unless its own entry says otherwise.
const READY: Duration = Duration::from_secs(25);

/// One kind of workspace program.
#[derive(Debug)]
pub struct Program {
    /// What people read in messages.
    pub name: &'static str,
    /// The worker's socket is `<id>.sock`, its folder `<id>/`, the containers
    /// `rast-<id>-<account>` and their labels `rast.<id>…`.
    pub id: &'static str,
    pub app_id: &'static str,
    pub package_id: &'static str,
    /// The program in the package's version folder.
    pub program: &'static str,
    pub package_mount: &'static str,
    pub socket_mount: &'static str,
    pub socket_name: &'static str,
    /// Where RAST serves it (no trailing slash).
    pub url_prefix: &'static str,
    /// Memory and cores of one container, unless RAST's settings say
    /// otherwise.
    pub limits: Limits,
    /// Administrators choose its limits in Control Panel → Settings → App
    /// resources, for themselves and for everyone else ([`super::limits`]).
    pub adjustable: bool,
    /// Processes and threads in one container; `None`: no limit.
    pub pids: Option<u32>,
    /// Size of its `/tmp` (memory-backed), in MiB; `None`: the kernel's
    /// default for a tmpfs (half of the server's memory), and it only takes
    /// memory for what is written to it.
    pub tmp_mb: Option<u64>,
    pub max_running: usize,
    pub stop: StopWhen,
    /// It runs a virtual machine: the container gets `/dev/kvm` (and nothing
    /// else of the server's devices).
    pub kvm: bool,
    /// It shows the shared folders the account may use, beside its home
    /// folder.
    pub shares: bool,
    /// An administrator's may be opened on the server's own MySQL: RAST's
    /// folder for that is mounted in its container
    /// ([`crate::server_mysql::phpmyadmin`]).
    pub server_mysql: bool,
    /// How the program is started ([`Program::args`]).
    pub launch: Launch,
    /// RAST passes its requests on with [`Self::url_prefix`] kept in the
    /// path: the program's pages live below the same path as in the browser
    /// (phpMyAdmin's links and cookies name it).
    pub keep_prefix: bool,
    /// Asked before the program stops by itself (its window was closed, the
    /// package was updated): a path that answers `{"busy": true}` while it
    /// has work to finish. A version without it stops as it did.
    pub busy_path: Option<&'static str>,
    /// Seconds it may take to shut down cleanly once asked (a phone saving
    /// its apps' data, a database writing out what it holds) before it is
    /// stopped hard; `None`: stopped at once.
    pub stop_grace: Option<u32>,
    /// How long it gets to answer on its socket after its container starts
    /// (less than [`super::START_TIMEOUT`], which waits for all of it).
    pub ready: Duration,
}

/// How a program is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// code-server's own options, on [`Program::socket_name`].
    CodeServer,
    /// `<program> serve <socket>`: RAST's own programs in App Center
    /// packages (they answer on the socket once ready).
    Serve,
}

/// When a workspace stops by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopWhen {
    /// After this long without an open connection.
    Idle(Duration),
    /// When its window is closed: no window of the app in the account's
    /// desktop session (a window there keeps it, also while no browser shows
    /// it) and no open connection, for this long (a reload, or the moment
    /// between closing a window and opening it again).
    WindowClosed(Duration),
    /// Only when the account turns it off: it is switched on and off, and
    /// what is switched on starts again by itself (after the server
    /// restarted, the package was updated). A database other programs use.
    Manual,
}

/// VS Code (the `code-server` package): no limit on memory or cores unless
/// administrators chose one, none on processes or `/tmp` (builds and coding
/// agents start thousands of threads), and it goes on as long as its window
/// is open in RAST.
pub static CODE: Program = Program {
    name: "VS Code",
    id: "code",
    app_id: APP_ID,
    package_id: PACKAGE_ID,
    program: PROGRAM,
    package_mount: PACKAGE_MOUNT,
    socket_mount: SOCKET_MOUNT,
    socket_name: SOCKET_NAME,
    url_prefix: URL_PREFIX,
    limits: Limits::NONE,
    adjustable: true,
    // Builds and coding agents start thousands of threads, and a full /tmp
    // or process table breaks VS Code's terminals and previews.
    pids: None,
    tmp_mb: None,
    max_running: MAX_RUNNING,
    stop: StopWhen::WindowClosed(WINDOW_CLOSED_STOP),
    kvm: false,
    shares: true,
    server_mysql: false,
    launch: Launch::CodeServer,
    keep_prefix: false,
    busy_path: None,
    stop_grace: None,
    ready: READY,
};

/// An Android phone (the `android-emulator` package): the package's program
/// downloads Google's emulator into the person's home folder once they
/// accepted its licence, and runs it. Administrators only
/// ([`crate::access::app_admin_only`]).
pub static PHONE: Program = Program {
    name: "Android Emulator",
    id: "android",
    app_id: "android",
    package_id: "android-emulator",
    program: "bin/rast-android",
    package_mount: "/opt/rast-android",
    socket_mount: "/run/rast-android",
    socket_name: "phone.sock",
    url_prefix: "/api/android/phone",
    // As administrators choose in Control Panel → Apps: none by default, as
    // Android Studio's emulator on a desktop computer.
    limits: Limits::NONE,
    adjustable: true,
    pids: None,
    tmp_mb: None,
    max_running: 2,
    stop: StopWhen::Idle(IDLE_STOP),
    kvm: true,
    shares: false,
    server_mysql: false,
    launch: Launch::Serve,
    keep_prefix: false,
    busy_path: None,
    stop_grace: Some(18),
    ready: READY,
};

/// A MySQL server of the account's own (the `mysql` package): its databases
/// are files in the account's home folder ([`MYSQL_DIR`]), and it listens on
/// a socket there ([`MYSQL_SOCKET`]) and on no port, so the account's
/// programs reach it from Terminal, VS Code and phpMyAdmin, and no one
/// else's do. It runs while the account has it switched on.
pub static MYSQL: Program = Program {
    name: "MySQL",
    id: "mysql",
    app_id: "mysql",
    package_id: "mysql",
    program: "bin/rast-mysql",
    package_mount: "/opt/rast-mysql",
    socket_mount: "/run/rast-mysql",
    socket_name: "mysql.sock",
    url_prefix: "/api/mysql/server",
    // As administrators choose in Control Panel → Settings → App resources.
    limits: Limits::NONE,
    adjustable: true,
    pids: None,
    tmp_mb: None,
    max_running: 64,
    stop: StopWhen::Manual,
    kvm: false,
    shares: false,
    server_mysql: false,
    launch: Launch::Serve,
    keep_prefix: false,
    // InnoDB writes out what it holds; a hard stop costs a recovery at the
    // next start, never data that was committed.
    busy_path: None,
    stop_grace: Some(25),
    // The first start makes the data directory, which takes longer on a slow
    // disk: it goes on, and who asked hears that it is starting. The answer
    // has to come well within `START_TIMEOUT`.
    ready: Duration::from_secs(60),
};

/// phpMyAdmin (the `phpmyadmin` package) for the account's own MySQL server:
/// signed in as the server's `root` through its socket in the home folder,
/// served at `/phpmyadmin/` while its window is open.
pub static PHPMYADMIN: Program = Program {
    name: "phpMyAdmin",
    id: "phpmyadmin",
    app_id: "phpmyadmin",
    package_id: "phpmyadmin",
    program: "bin/rast-phpmyadmin",
    package_mount: "/opt/rast-phpmyadmin",
    socket_mount: "/run/rast-phpmyadmin",
    socket_name: "http.sock",
    url_prefix: "/phpmyadmin",
    limits: Limits::NONE,
    adjustable: true,
    pids: None,
    tmp_mb: None,
    max_running: MAX_RUNNING,
    stop: StopWhen::WindowClosed(WINDOW_CLOSED_STOP),
    kvm: false,
    shares: false,
    server_mysql: true,
    launch: Launch::Serve,
    keep_prefix: true,
    busy_path: None,
    stop_grace: None,
    ready: READY,
};

/// RAST DB Studio (the `rast-db` package) for the account's own databases:
/// its MySQL server, its SQLite files and, for administrators, servers
/// elsewhere. It runs as the account and keeps its connections in the home
/// folder ([`DB_STUDIO_DIR`]), so what one person saves stays theirs, and
/// RAST serves it at `/api/dbstudio/mine/` while its window is open. The
/// server's own databases are the package's app server, for administrators
/// (`/api/db`).
pub static DB_STUDIO: Program = Program {
    name: "RAST DB Studio",
    id: "dbstudio",
    app_id: "db",
    package_id: "rast-db",
    program: "bin/rast-db",
    package_mount: "/opt/rast-db",
    socket_mount: "/run/rast-db",
    socket_name: "http.sock",
    url_prefix: "/api/dbstudio/mine",
    limits: Limits::NONE,
    adjustable: true,
    pids: None,
    tmp_mb: None,
    max_running: MAX_RUNNING,
    stop: StopWhen::WindowClosed(WINDOW_CLOSED_STOP),
    kvm: false,
    shares: false,
    server_mysql: false,
    launch: Launch::Serve,
    keep_prefix: false,
    // A restore of some hundred megabytes outlasts its window.
    busy_path: Some("/busy"),
    // A backup it writes is finished or removed.
    stop_grace: Some(5),
    ready: READY,
};

/// RAST Code (the `rast-code` package): what its window asks of the server,
/// as the account and in its home folder and shared folders: terminals,
/// searches, Git and language servers, over one WebSocket. The window itself
/// is a page of RAST's own, and files go through File Station's API.
pub static EDITOR: Program = Program {
    name: "RAST Code",
    id: "editor",
    app_id: "rast-code",
    package_id: "rast-code",
    program: "bin/rast-code-server",
    package_mount: "/opt/rast-code",
    socket_mount: "/run/rast-editor",
    socket_name: "http.sock",
    url_prefix: "/api/rast-code/server",
    limits: Limits::NONE,
    adjustable: true,
    // Its terminals run builds and coding agents, as VS Code's do.
    pids: None,
    tmp_mb: None,
    max_running: MAX_RUNNING,
    stop: StopWhen::WindowClosed(WINDOW_CLOSED_STOP),
    kvm: false,
    shares: true,
    server_mysql: false,
    launch: Launch::Serve,
    keep_prefix: false,
    // What runs in a terminal goes on without the window.
    busy_path: Some("/busy"),
    // Shells and their programs hear that it is over.
    stop_grace: Some(5),
    ready: READY,
};

/// The first version of the `rast-db` package that runs for one account
/// ([`DB_STUDIO`]); an older one is the app server only.
pub const DB_STUDIO_SINCE: &str = "0.4.0";

/// RAST DB Studio keeps the account's connections, history and backups here,
/// below the home folder.
pub const DB_STUDIO_DIR: &str = ".local/share/rast-db";

/// The account's MySQL server keeps its files here, below the home folder:
/// `data/`, its log, and the password of its `root`
/// ([`MYSQL_CLIENT_FILE`]).
pub const MYSQL_DIR: &str = ".local/share/rast-mysql";
/// The account's MySQL server listens here, below the home folder.
pub const MYSQL_SOCKET: &str = ".local/share/rast-mysql/mysqld.sock";
/// `[client]` options for the account's MySQL server (socket, user `root`
/// and its password), below the home folder: `mysql --defaults-file=…`.
pub const MYSQL_CLIENT_FILE: &str = ".local/share/rast-mysql/client.cnf";

/// The adb server of the person's phone, below their home folder: the phone's
/// container and their VS Code share that folder and nothing else.
pub const ADB_SOCKET: &str = ".android/rast-adb.sock";

/// Every program that runs for one account at a time.
pub static ALL: [&Program; 6] = [&CODE, &PHONE, &MYSQL, &PHPMYADMIN, &DB_STUDIO, &EDITOR];

impl Program {
    /// Containers are named `<prefix><account id>`.
    pub fn container(&self, owner: i64) -> String {
        format!("rast-{}-{owner}", self.id)
    }

    /// Label on every container of the program (`1`).
    pub fn label(&self) -> String {
        format!("rast.{}", self.id)
    }

    pub fn label_user(&self) -> String {
        format!("rast.{}.user", self.id)
    }

    /// Label: the package version the container runs.
    pub fn label_version(&self) -> String {
        format!("rast.{}.version", self.id)
    }

    /// Label: the shared folders mounted in the container
    /// ([`super::encode_shares`]).
    pub fn label_shares(&self) -> String {
        format!("rast.{}.shares", self.id)
    }

    /// Its workspace has RAST's command line ([`crate::cli`]): VS Code's, for
    /// its terminals and the AI programs in it. RAST Code brings a `rast` of
    /// its own.
    pub fn has_cli(&self) -> bool {
        self.launch == Launch::CodeServer
    }

    /// The worker's socket, next to `worker.sock`.
    pub fn control_socket(&self, worker_socket: &Path) -> PathBuf {
        worker_socket.with_file_name(format!("{}.sock", self.id))
    }

    /// The folder the worker keeps for one account: `<run dir>/<id>/<account>`
    /// (its passwd and group files, and `sock/`).
    pub fn workspace_dir(&self, worker_socket: &Path, owner: i64) -> PathBuf {
        worker_socket
            .with_file_name(self.id)
            .join(owner.to_string())
    }

    /// Where the account's program listens, as the web server sees it.
    pub fn workspace_socket(&self, worker_socket: &Path, owner: i64) -> PathBuf {
        self.workspace_dir(worker_socket, owner)
            .join("sock")
            .join(self.socket_name)
    }

    /// The program's arguments; `home` is the home folder in the container.
    pub fn args(&self, home: &str) -> Vec<String> {
        let socket = format!("{}/{}", self.socket_mount, self.socket_name);
        if self.launch == Launch::Serve {
            return vec!["serve".into(), socket];
        }
        let grace = RECONNECT_GRACE_SECS.to_string();
        // Its own sign-in is off: RAST signs the account in.
        [
            "--socket",
            &socket,
            "--socket-mode",
            "600",
            "--auth",
            "none",
            "--disable-telemetry",
            "--disable-update-check",
            "--disable-getting-started-override",
            "--reconnection-grace-time",
            &grace,
            home,
        ]
        .map(str::to_string)
        .to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_share_nothing_by_name() {
        let worker = Path::new("/run/rast/worker.sock");
        for (program, id) in [
            (&CODE, "code"),
            (&PHONE, "android"),
            (&MYSQL, "mysql"),
            (&PHPMYADMIN, "phpmyadmin"),
            (&DB_STUDIO, "dbstudio"),
            (&EDITOR, "editor"),
        ] {
            assert_eq!(program.container(7), format!("rast-{id}-7"));
            assert_eq!(program.label_user(), format!("rast.{id}.user"));
            assert_eq!(
                program.control_socket(worker),
                Path::new(&format!("/run/rast/{id}.sock"))
            );
        }
        assert_eq!(
            PHONE.workspace_socket(worker, 7),
            Path::new("/run/rast/android/7/sock/phone.sock")
        );
        assert!(!CODE.kvm && PHONE.kvm);
        assert!(CODE.shares && !PHONE.shares);
        assert!(CODE.adjustable && PHONE.adjustable);
        assert_eq!(
            PHONE.args("/home/alice"),
            ["serve", "/run/rast-android/phone.sock"]
        );
        assert!(crate::access::app_admin_only(PHONE.app_id));
    }

    #[test]
    fn mysql_and_phpmyadmin_are_rasts_own_programs() {
        assert_eq!(
            MYSQL.args("/home/alice"),
            ["serve", "/run/rast-mysql/mysql.sock"]
        );
        assert_eq!(
            PHPMYADMIN.args("/home/alice"),
            ["serve", "/run/rast-phpmyadmin/http.sock"]
        );
        assert_eq!(MYSQL.stop, StopWhen::Manual);
        assert!(matches!(PHPMYADMIN.stop, StopWhen::WindowClosed(_)));
        assert!(PHPMYADMIN.keep_prefix && !MYSQL.keep_prefix && !CODE.keep_prefix);
        assert!(MYSQL.stop_grace.is_some() && CODE.stop_grace.is_none());
        for program in [&CODE, &PHONE, &MYSQL, &PHPMYADMIN, &DB_STUDIO, &EDITOR] {
            assert!(
                program.ready < super::super::START_TIMEOUT,
                "{}",
                program.name
            );
        }
        assert!(MYSQL.adjustable && PHPMYADMIN.adjustable);
        assert!(!MYSQL.kvm && !PHPMYADMIN.kvm && !MYSQL.shares && !PHPMYADMIN.shares);
        assert!(MYSQL_SOCKET.starts_with(MYSQL_DIR) && MYSQL_CLIENT_FILE.starts_with(MYSQL_DIR));
        // Neither is anyone's by default: they run the account's code and
        // keep its data, like Terminal.
        for app in [MYSQL.app_id, PHPMYADMIN.app_id] {
            assert!(!crate::access::app_default_allowed(app));
            assert!(!crate::access::app_admin_only(app));
        }
    }

    #[test]
    fn db_studio_runs_for_one_account_while_its_window_is_open() {
        assert_eq!(
            DB_STUDIO.args("/home/alice"),
            ["serve", "/run/rast-db/http.sock"]
        );
        assert!(matches!(DB_STUDIO.stop, StopWhen::WindowClosed(_)));
        assert!(!DB_STUDIO.keep_prefix && !DB_STUDIO.server_mysql && !DB_STUDIO.kvm);
        assert!(DB_STUDIO.adjustable);
        // The window is the package's app: one grant opens both of its parts.
        assert_eq!(DB_STUDIO.app_id, "db");
        assert_eq!(DB_STUDIO.package_id, "rast-db");
        assert!(!crate::access::app_admin_only(DB_STUDIO.app_id));
    }

    #[test]
    fn rast_code_is_made_like_vs_code() {
        assert_eq!(
            EDITOR.args("/home/alice"),
            ["serve", "/run/rast-editor/http.sock"]
        );
        assert_eq!(EDITOR.stop, CODE.stop);
        assert!(EDITOR.shares && EDITOR.adjustable && !EDITOR.kvm && !EDITOR.keep_prefix);
        assert_eq!(EDITOR.pids, CODE.pids);
        assert_eq!(EDITOR.tmp_mb, CODE.tmp_mb);
        // What runs in its terminals is asked about before it stops.
        assert_eq!(EDITOR.busy_path, Some("/busy"));
        // It runs the account's code: granted like Terminal and VS Code.
        assert!(!crate::access::app_default_allowed(EDITOR.app_id));
        assert!(!crate::access::app_admin_only(EDITOR.app_id));
    }
}

//! The programs RAST runs for one account in a container of its own, next to
//! its Terminal sandbox: VS Code ([`CODE`]) and an Android phone ([`PHONE`]).
//! Both come from App Center, work on the account's home folder, listen on a
//! Unix socket only and are served by RAST to the signed-in account. What
//! differs is written down here; everything else is shared.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use super::{
    APP_ID, IDLE_STOP, MAX_RUNNING, PACKAGE_ID, PACKAGE_MOUNT, PROGRAM, RECONNECT_GRACE_SECS,
    SOCKET_MOUNT, SOCKET_NAME, URL_PREFIX, WINDOW_CLOSED_STOP,
};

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
    /// What one container may use; `None`: as much as the server has.
    pub limits: Option<Limits>,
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
}

/// Memory, CPUs and processes of one container.
#[derive(Debug)]
pub struct Limits {
    /// Memory (and memory + swap) for accounts that are not administrators,
    /// and for those, in MiB.
    pub memory_mb: u64,
    pub admin_memory_mb: u64,
    pub cpus: &'static str,
    /// Processes and threads.
    pub pids: u32,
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
}

/// VS Code (the `code-server` package): what runs in it (builds, coding
/// agents, their terminals) may use the server as it needs, and it goes on
/// as long as its window is open in RAST.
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
    limits: None,
    tmp_mb: None,
    max_running: MAX_RUNNING,
    stop: StopWhen::WindowClosed(WINDOW_CLOSED_STOP),
    kvm: false,
    shares: true,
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
    // 2 GB of phone, the emulator around it, and its disk's page cache.
    limits: Some(Limits {
        memory_mb: 5120,
        admin_memory_mb: 5120,
        cpus: "6",
        pids: 2048,
    }),
    tmp_mb: Some(512),
    max_running: 2,
    stop: StopWhen::Idle(IDLE_STOP),
    kvm: true,
    shares: false,
};

/// The adb server of the person's phone, below their home folder: the phone's
/// container and their VS Code share that folder and nothing else.
pub const ADB_SOCKET: &str = ".android/rast-adb.sock";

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

    /// Memory of one container, if it has a limit: only administrators'
    /// have a network.
    pub fn memory(&self, network: bool) -> Option<u64> {
        let limits = self.limits.as_ref()?;
        Some(if network {
            limits.admin_memory_mb
        } else {
            limits.memory_mb
        })
    }

    /// The program's arguments; `home` is the home folder in the container.
    pub fn args(&self, home: &str) -> Vec<String> {
        let socket = format!("{}/{}", self.socket_mount, self.socket_name);
        if self.kvm {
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
    fn the_two_programs_share_nothing_by_name() {
        let worker = Path::new("/run/rast/worker.sock");
        for (program, id) in [(&CODE, "code"), (&PHONE, "android")] {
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
        assert_eq!(
            PHONE.args("/home/alice"),
            ["serve", "/run/rast-android/phone.sock"]
        );
        assert!(crate::access::app_admin_only(PHONE.app_id));
    }
}

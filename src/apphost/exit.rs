//! Learns that a program which is not RAST's child has ended, without asking
//! systemd again and again.
//!
//! An app's server runs in a unit of its own, so RAST cannot wait for it as
//! for a child. The kernel tells anyone who holds the process's pidfd: it
//! becomes readable when the process ends. Where that is not to be had, the
//! caller asks the root helper every few seconds instead.

#[cfg(target_os = "linux")]
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
#[cfg(target_os = "linux")]
use tokio::io::{unix::AsyncFd, Interest};

/// A running process whose end [`Self::ended`] waits for.
pub(super) struct Process {
    #[cfg(target_os = "linux")]
    pidfd: AsyncFd<OwnedFd>,
}

#[cfg(target_os = "linux")]
impl Process {
    /// `None` when there is no such process (any more), or no way to be told.
    pub(super) fn watch(pid: u32) -> Option<Self> {
        let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)?;
        // SAFETY: pidfd_open takes a pid and flags, touches no memory, and
        // answers a new close-on-exec descriptor or -1.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let raw = RawFd::try_from(raw).ok().filter(|raw| *raw >= 0)?;
        // SAFETY: the descriptor was just made and belongs to nobody else.
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: an `OwnedFd` holds one open descriptor, always the same one,
        // and the `AsyncFd` keeps it until it is dropped.
        let pidfd = unsafe { AsyncFd::register_with_interest(owned, Interest::READABLE) }.ok()?;
        Some(Self { pidfd })
    }

    /// Resolves once the process has ended.
    pub(super) async fn ended(&self) {
        let _ = self.pidfd.readable().await;
    }
}

#[cfg(not(target_os = "linux"))]
impl Process {
    pub(super) fn watch(_pid: u32) -> Option<Self> {
        None
    }

    pub(super) async fn ended(&self) {
        std::future::pending::<()>().await;
    }
}

/// [`Process::ended`] of a process that may not be watched: never, then.
pub(super) async fn ended(process: Option<&Process>) {
    match process {
        Some(process) => process.ended().await,
        None => std::future::pending().await,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn tells_when_a_process_ends_and_not_before() {
        // A process of its own, as a unit's is: what tells is the pidfd, not
        // the wait below.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let process = Process::watch(child.id()).expect("a running process");
        let early = tokio::time::timeout(Duration::from_millis(150), process.ended()).await;
        assert!(early.is_err(), "it still runs");

        child.kill().unwrap();
        tokio::time::timeout(Duration::from_secs(5), process.ended())
            .await
            .expect("told of its end");
        child.wait().unwrap();
        assert!(Process::watch(child.id()).is_none(), "nothing to watch");
    }

    #[tokio::test]
    async fn no_process_is_nothing_to_wait_for() {
        assert!(Process::watch(0).is_none());
        assert!(Process::watch(u32::MAX).is_none());
        let never = tokio::time::timeout(Duration::from_millis(50), ended(None)).await;
        assert!(never.is_err());
    }
}

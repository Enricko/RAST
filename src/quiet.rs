//! Work nobody waits for.

/// This thread gets the processor's and the disk's time that nobody else
/// wants. It stays so: use it on a thread of its own, never in a pool.
pub fn give_way() {
    #[cfg(target_os = "linux")]
    // SAFETY: both calls change this thread's own priority and no memory.
    unsafe {
        /// `ioprio_set`: this thread (`IOPRIO_WHO_PROCESS`), idle class.
        const WHO_PROCESS: libc::c_int = 1;
        const IDLE: libc::c_int = 3 << 13;
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        libc::syscall(libc::SYS_ioprio_set, WHO_PROCESS, 0, IDLE);
    }
}

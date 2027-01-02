//! What the guard sees of the server and can do to it: the real one is
//! [`super::kernel::Kernel`], the tests play a server of their own.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How long programs waited for something: shares of the last ten seconds in
/// percent, and microseconds since the start of the server.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stall {
    /// At least one program waited.
    pub some: f64,
    /// Every program that had something to do waited.
    pub full: f64,
    pub full_us: u64,
}

/// The server as a whole.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Host {
    pub total: u64,
    /// What programs can still take without swapping, as the kernel counts:
    /// the code of running programs is in it, although they need it.
    pub available: u64,

    pub swap_total: u64,
    pub swap_free: u64,
    pub cpus: u32,
    /// Processor time all programs used so far, in microseconds.
    pub busy_us: u64,
    /// Processes and threads, and how many there can be.
    pub tasks: u64,
    pub tasks_max: u64,
    pub memory: Stall,
    pub disk: Stall,
}

/// A program as the server runs it: a service, a sign-in, a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// Its place in the cgroup tree: `system.slice/nginx.service`.
    pub path: String,
    /// The kernel's number of the cgroup: a restarted program has another.
    pub id: u64,
    /// All memory counted for it, cached files included.
    pub memory: u64,
}

/// The memory of a program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    /// What it cannot give back, in memory and in the swap.
    pub memory: u64,
    pub swapped: u64,
    /// Files it runs from or has mapped: the kernel counts them as available,
    /// although a program without them stands still.
    pub mapped: u64,
}

/// A disk by the kernel's numbers.
pub type Device = (u32, u32);

/// What a program read and wrote so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub read: u64,
    pub written: u64,
    pub reads: u64,
    pub writes: u64,
}

/// One process, named so that a number given to another one is noticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Pid {
    pub pid: u32,
    /// When it started, in the kernel's ticks.
    pub started: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub id: Pid,
    pub parent: u32,
    pub name: String,
    /// Memory only it has, swapped out or not (when that was asked for).
    pub memory: u64,
    pub threads: u32,
    /// Processor time in the kernel's ticks.
    pub ticks: u64,
    /// Somebody can type to it.
    pub terminal: bool,
    /// Its session: the shell of a terminal leads one, and its number is the
    /// shell's.
    pub session: u32,
    /// It waits for a disk right now.
    pub waiting: bool,
}

/// How a paused process does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub stopped: bool,
    /// A request to end waits for it, which it can follow only when it runs.
    pub asked_to_end: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Stop,
    Continue,
    End,
    Kill,
}

/// How often a program came to its limits on memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AtLimit {
    /// It wanted more than its ceiling and was slowed.
    pub pushed: u64,
    /// The kernel ended a process of it.
    pub killed: u64,
}

/// Which waiting is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    Memory,
    Disk,
}

pub trait World {
    fn host(&mut self) -> Option<Host>;
    fn programs(&mut self) -> Vec<Program>;
    /// The number of the cgroup at `path` now.
    fn id(&mut self, path: &str) -> Option<u64>;
    fn needs(&mut self, path: &str) -> Option<Needs>;
    fn stall(&mut self, path: &str, of: Resource) -> Option<Stall>;
    /// Processor time in microseconds.
    fn busy_us(&mut self, path: &str) -> Option<u64>;
    fn traffic(&mut self, path: &str) -> Option<BTreeMap<Device, Traffic>>;
    /// What it wrote that waits in the memory until a disk has it.
    fn unwritten(&mut self, path: &str) -> Option<u64>;
    /// How long each disk had something to do so far, in milliseconds.
    fn busy_disks(&mut self) -> BTreeMap<Device, u64>;
    /// How many processes and threads it has.
    fn tasks(&mut self, path: &str) -> Option<u64>;
    /// All processes in it, with the memory each one has if that is needed.
    fn processes(&mut self, path: &str, memory: bool) -> Vec<Process>;
    /// What the kernel counted at its limits on memory.
    fn at_limit(&mut self, path: &str) -> Option<AtLimit>;
    /// A limit as the kernel shows it, without the line's end.
    fn limit(&mut self, path: &str, file: &str) -> Option<String>;
    /// Sets a limit. It may take effect a moment later.
    fn set(&mut self, path: &str, file: &str, value: &str) -> bool;
    /// Makes a whole unit stand still, or go on again. Answers whether it
    /// does.
    fn freeze(&mut self, path: &str, still: bool) -> bool;
    /// Lets programs have limits of this kind (`io`), where the server
    /// started without.
    fn switch_on(&mut self, controller: &str);
    fn look(&mut self, process: Pid) -> Option<Look>;
    fn send(&mut self, process: Pid, signal: Signal) -> bool;
    /// Moves a process, with its threads, by `steps` of niceness.
    fn nice(&mut self, process: Pid, steps: i32) -> bool;
}

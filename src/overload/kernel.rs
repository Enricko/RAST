//! The real server: `/proc`, the cgroup v2 tree and signals.
//!
//! It reads only files that never wait for the program they are about
//! (`stat`, `status`; not `cmdline` or `smaps`, which can hang on a program
//! that waits for memory). Limits on memory are written by a thread of their
//! own: the kernel makes the writer free the memory a lower limit asks for,
//! and that can take a while.

use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    os::{
        fd::{FromRawFd, OwnedFd, RawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::mpsc,
};

use super::world::{
    AtLimit, Device, Host, Look, Needs, Pid, Process, Program, Resource, Signal, Stall, Traffic,
    World,
};

/// The most programs, folders below them and processes looked at.
const MAX_PROGRAMS: usize = 3000;
const MAX_DEPTH: usize = 8;
const MAX_PROCESSES: usize = 50_000;
/// The most that is read of one file.
const CAP: u64 = 1 << 20;

/// Kinds of units that hold no program worth a limit.
const OTHER_UNITS: &[&str] = &[".mount", ".swap", ".socket", ".device", ".automount"];

pub struct Kernel {
    proc: PathBuf,
    cgroup: PathBuf,
    slow: Option<mpsc::Sender<(PathBuf, String)>>,
    /// Names the unit that stands still for a moment, for the guard after
    /// this one.
    still: Option<PathBuf>,
    text: Vec<u8>,
}

impl Kernel {
    /// `/proc` and `/sys/fs/cgroup`, or a copy of them in tests.
    pub fn new(proc: impl Into<PathBuf>, cgroup: impl Into<PathBuf>) -> Self {
        Self {
            proc: proc.into(),
            cgroup: cgroup.into(),
            slow: None,
            still: None,
            text: Vec::with_capacity(16 * 1024),
        }
    }

    /// Notes in `file` which unit stands still, and lets one go on that a
    /// guard left so when it was ended in that very moment.
    pub fn note_still(&mut self, file: PathBuf) {
        if let Ok(path) = fs::read_to_string(&file) {
            self.still = Some(file);
            self.freeze(&path, false);
        } else {
            self.still = Some(file);
        }
    }

    /// Writes limits on memory in a thread of their own from now on.
    pub fn write_aside(&mut self) -> std::io::Result<()> {
        let (send, receive) = mpsc::channel::<(PathBuf, String)>();
        std::thread::Builder::new()
            .name("limits".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                while let Ok((path, value)) = receive.recv() {
                    let _ = write(&path, &value);
                }
            })?;
        self.slow = Some(send);
        Ok(())
    }

    /// Whether this server has what limits need: one cgroup tree (version 2)
    /// that counts memory.
    pub fn has_limits(&self) -> bool {
        fs::read_to_string(self.cgroup.join("cgroup.controllers"))
            .is_ok_and(|text| text.split_whitespace().any(|name| name == "memory"))
    }

    /// Whether the kernel tells how long programs wait.
    pub fn has_pressure(&mut self) -> bool {
        let path = self.proc.join("pressure/memory");
        self.read(&path).is_some()
    }

    fn read(&mut self, path: &Path) -> Option<String> {
        self.text.clear();
        fs::File::open(path)
            .ok()?
            .take(CAP)
            .read_to_end(&mut self.text)
            .ok()?;
        Some(String::from_utf8_lossy(&self.text).into_owned())
    }

    fn file(&self, path: &str, file: &str) -> PathBuf {
        self.cgroup.join(path).join(file)
    }

    fn number(&mut self, path: &str, file: &str) -> Option<u64> {
        let file = self.file(path, file);
        self.read(&file)?.trim().parse().ok()
    }

    /// The programs below `path`: a service or a scope whole, whatever is
    /// inside it; folders of others (Docker's, LXC's) down to the first with
    /// processes of its own.
    fn walk(&mut self, path: &str, depth: usize, found: &mut Vec<Program>) {
        let Ok(folders) = fs::read_dir(self.cgroup.join(path)) else {
            return;
        };
        for folder in folders.flatten() {
            if found.len() >= MAX_PROGRAMS {
                return;
            }
            if !folder.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(name) = folder.file_name().into_string() else {
                continue;
            };
            if OTHER_UNITS.iter().any(|kind| name.ends_with(kind)) {
                continue;
            }
            let below = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}/{name}")
            };
            let unit = name.ends_with(".service") || name.ends_with(".scope");
            let other = !unit && !name.ends_with(".slice");
            if unit || (other && self.has_processes(&below)) {
                let Ok(id) = folder.metadata().map(|meta| meta.ino()) else {
                    continue;
                };
                let Some(memory) = self.number(&below, "memory.current") else {
                    continue;
                };
                found.push(Program {
                    path: below,
                    id,
                    memory,
                });
            } else if depth < MAX_DEPTH {
                self.walk(&below, depth + 1, found);
            }
        }
    }

    fn has_processes(&mut self, path: &str) -> bool {
        let file = self.file(path, "cgroup.procs");
        self.read(&file).is_some_and(|text| !text.trim().is_empty())
    }

    /// Every process in a program, those in folders below it too.
    fn pids(&mut self, path: &str, depth: usize, found: &mut Vec<u32>) {
        let file = self.file(path, "cgroup.procs");
        if let Some(text) = self.read(&file) {
            found.extend(
                text.lines()
                    .filter_map(|line| line.trim().parse::<u32>().ok()),
            );
        }
        if depth >= MAX_DEPTH || found.len() >= MAX_PROCESSES {
            return;
        }
        let Ok(folders) = fs::read_dir(self.cgroup.join(path)) else {
            return;
        };
        for folder in folders.flatten() {
            if !folder.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            if let Ok(name) = folder.file_name().into_string() {
                self.pids(&format!("{path}/{name}"), depth + 1, found);
            }
        }
    }

    fn process(&mut self, pid: u32, memory: bool) -> Option<Process> {
        let folder = self.proc.join(pid.to_string());
        let stat = self.read(&folder.join("stat"))?;
        let mut process = parse_stat(&stat)?;
        if !memory {
            return Some(process);
        }
        let status = self.read(&folder.join("status"))?;
        process.memory = kilobytes(&status, "RssAnon")
            + kilobytes(&status, "RssShmem")
            + kilobytes(&status, "VmSwap");
        Some(process)
    }

    /// Memory ZFS gives back when programs need it: the kernel counts it as
    /// used.
    fn zfs_cache(&mut self) -> u64 {
        let path = self.proc.join("spl/kstat/zfs/arcstats");
        let Some(text) = self.read(&path) else {
            return 0;
        };
        let value = |name: &str| {
            text.lines()
                .find_map(|line| {
                    let mut words = line.split_whitespace();
                    (words.next() == Some(name)).then(|| words.nth(1))?
                })
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
        };
        value("size").saturating_sub(value("c_min"))
    }
}

fn write(path: &Path, value: &str) -> std::io::Result<()> {
    use std::io::Write;
    // Newer kernels leave the freeing to the program when the file is opened
    // this way; older ones ignore it.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    file.write_all(value.as_bytes())
}

/// `VmSwap:   123 kB` of a status file, in bytes.
fn kilobytes(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        * 1024
}

/// A process from `/proc/<pid>/stat`; its name may hold anything.
fn parse_stat(text: &str) -> Option<Process> {
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let pid = text[..open].trim().parse().ok()?;
    let name = text.get(open + 1..close)?.to_string();
    let words: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    let number = |at: usize| words.get(at).and_then(|word| word.parse::<u64>().ok());
    Some(Process {
        id: Pid {
            pid,
            started: number(19)?,
        },
        parent: words.get(1)?.parse().ok()?,
        name: name.chars().filter(|c| !c.is_control()).collect(),
        memory: 0,
        threads: number(17).and_then(|n| u32::try_from(n).ok()).unwrap_or(1),
        ticks: number(11)? + number(12)?,
        terminal: words.get(4).is_some_and(|tty| *tty != "0"),
        session: words.get(3)?.parse().unwrap_or(0),
        waiting: words.first() == Some(&"D"),
    })
}

/// `some avg10=1.23 … total=456` and `full …` of a pressure file.
pub(super) fn parse_stall(text: &str) -> Option<Stall> {
    let field = |line: &str, name: &str| {
        text.lines()
            .find(|l| l.starts_with(line))?
            .split_whitespace()
            .find_map(|word| word.strip_prefix(name))
            .map(str::to_string)
    };
    Some(Stall {
        some: field("some", "avg10=")?.parse().ok()?,
        full: field("full", "avg10=")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0),
        full_us: field("full", "total=")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
    })
}

/// `259:0 rbytes=1 wbytes=2 rios=3 wios=4 …` for every disk. Memory that
/// plays a disk (ram, zram) and files that do (loop) are left out: their
/// traffic is counted where it ends up.
pub(super) fn parse_traffic(text: &str) -> BTreeMap<Device, Traffic> {
    let mut disks = BTreeMap::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some((major, minor)) = words.next().and_then(|word| word.split_once(':')) else {
            continue;
        };
        let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) else {
            continue;
        };
        if matches!(major, 1 | 7) {
            continue;
        }
        let mut traffic = Traffic::default();
        for word in words {
            let Some((name, value)) = word.split_once('=') else {
                continue;
            };
            let value = value.parse().unwrap_or(0);
            match name {
                "rbytes" => traffic.read = value,
                "wbytes" => traffic.written = value,
                "rios" => traffic.reads = value,
                "wios" => traffic.writes = value,
                _ => {}
            }
        }
        disks.insert((major, minor), traffic);
    }
    disks
}

/// The milliseconds each disk had something to do, from `/proc/diskstats`.
fn parse_busy_disks(text: &str) -> BTreeMap<Device, u64> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let major = words.next()?.parse().ok()?;
            let minor = words.next()?.parse().ok()?;
            Some(((major, minor), words.nth(10)?.parse().ok()?))
        })
        .collect()
}

/// A program's memory from `memory.stat` and everything counted for it.
fn needs(counted: u64, stat: &str) -> Needs {
    let value = |name: &str| stat_field(stat, name).unwrap_or(0);
    let files = value("inactive_file") + value("active_file");
    Needs {
        // All but cached files and what the kernel can drop.
        memory: counted.saturating_sub(files + value("slab_reclaimable")),
        swapped: 0,
        // Shared memory is mapped too, but is no file.
        mapped: value("file_mapped")
            .saturating_sub(value("shmem"))
            .min(files),
    }
}

fn stat_field(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .and_then(|value| value.trim().parse().ok())
}

/// Signals that ask a program to end: hang-up, interrupt, quit, terminate.
const TO_END: u64 = 1 << 0 | 1 << 1 | 1 << 2 | 1 << 14;

impl World for Kernel {
    fn host(&mut self) -> Option<Host> {
        let path = self.proc.join("meminfo");
        let text = self.read(&path)?;
        let total = kilobytes(&text, "MemTotal");
        if total == 0 {
            return None;
        }
        let mut host = Host {
            total,
            available: (kilobytes(&text, "MemAvailable") + self.zfs_cache()).min(total),

            swap_total: kilobytes(&text, "SwapTotal"),
            swap_free: kilobytes(&text, "SwapFree"),
            cpus: std::thread::available_parallelism()
                .map_or(1, |n| u32::try_from(n.get()).unwrap_or(1)),
            ..Host::default()
        };
        for (file, stall) in [("memory", &mut host.memory), ("io", &mut host.disk)] {
            let path = self.proc.join("pressure").join(file);
            if let Some(read) = self.read(&path).and_then(|text| parse_stall(&text)) {
                *stall = read;
            }
        }
        let path = self.cgroup.join("cpu.stat");
        host.busy_us = self
            .read(&path)
            .and_then(|text| stat_field(&text, "usage_usec"))
            .unwrap_or(0);
        let path = self.proc.join("loadavg");
        host.tasks = self
            .read(&path)
            .and_then(|text| {
                text.split_whitespace()
                    .nth(3)?
                    .split_once('/')?
                    .1
                    .parse()
                    .ok()
            })
            .unwrap_or(0);
        let mut most = |file: &str| {
            let path = self.proc.join("sys/kernel").join(file);
            self.read(&path)
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(u64::MAX)
        };
        host.tasks_max = most("threads-max").min(most("pid_max"));
        Some(host)
    }

    fn programs(&mut self) -> Vec<Program> {
        let mut found = Vec::new();
        self.walk("", 0, &mut found);
        found
    }

    fn id(&mut self, path: &str) -> Option<u64> {
        fs::metadata(self.cgroup.join(path))
            .ok()
            .map(|meta| meta.ino())
    }

    fn needs(&mut self, path: &str) -> Option<Needs> {
        let counted = self.number(path, "memory.current")?;
        let file = self.file(path, "memory.stat");
        let stat = self.read(&file)?;
        Some(Needs {
            swapped: self.number(path, "memory.swap.current").unwrap_or(0),
            ..needs(counted, &stat)
        })
    }

    fn stall(&mut self, path: &str, of: Resource) -> Option<Stall> {
        let file = self.file(
            path,
            match of {
                Resource::Memory => "memory.pressure",
                Resource::Disk => "io.pressure",
            },
        );
        parse_stall(&self.read(&file)?)
    }

    fn busy_us(&mut self, path: &str) -> Option<u64> {
        let file = self.file(path, "cpu.stat");
        stat_field(&self.read(&file)?, "usage_usec")
    }

    fn traffic(&mut self, path: &str) -> Option<BTreeMap<Device, Traffic>> {
        let file = self.file(path, "io.stat");
        Some(parse_traffic(&self.read(&file)?))
    }

    fn unwritten(&mut self, path: &str) -> Option<u64> {
        let file = self.file(path, "memory.stat");
        let stat = self.read(&file)?;
        let on_its_way = stat_field(&stat, "file_writeback").unwrap_or(0);
        Some(stat_field(&stat, "file_dirty")? + on_its_way)
    }

    fn busy_disks(&mut self) -> BTreeMap<Device, u64> {
        let file = self.proc.join("diskstats");
        parse_busy_disks(&self.read(&file).unwrap_or_default())
    }

    fn tasks(&mut self, path: &str) -> Option<u64> {
        self.number(path, "pids.current")
    }

    fn processes(&mut self, path: &str, memory: bool) -> Vec<Process> {
        let mut pids = Vec::new();
        self.pids(path, 0, &mut pids);
        pids.truncate(MAX_PROCESSES);
        pids.into_iter()
            .filter_map(|pid| self.process(pid, memory))
            .collect()
    }

    fn at_limit(&mut self, path: &str) -> Option<AtLimit> {
        let file = self.file(path, "memory.events");
        let text = self.read(&file)?;
        Some(AtLimit {
            pushed: stat_field(&text, "high")?,
            killed: stat_field(&text, "oom_kill").unwrap_or(0),
        })
    }

    fn limit(&mut self, path: &str, file: &str) -> Option<String> {
        let file = self.file(path, file);
        Some(self.read(&file)?.trim_end().to_string())
    }

    fn set(&mut self, path: &str, file: &str, value: &str) -> bool {
        let path = self.file(path, file);
        if file.starts_with("memory.") {
            if let Some(slow) = &self.slow {
                return path.exists() && slow.send((path, value.to_string())).is_ok();
            }
        }
        write(&path, value).is_ok()
    }

    fn freeze(&mut self, path: &str, still: bool) -> bool {
        let file = self.file(path, "cgroup.freeze");
        if still
            && self
                .still
                .as_ref()
                .is_some_and(|note| fs::write(note, path).is_err())
        {
            return false;
        }
        let done = write(&file, if still { "1" } else { "0" }).is_ok();
        if let Some(note) = self.still.as_ref().filter(|_| !(still && done)) {
            let _ = fs::remove_file(note);
        }
        if !done {
            return false;
        }
        // A process that is being started comes to a stand a moment later.
        let events = self.file(path, "cgroup.events");
        for _ in 0..100 {
            let frozen = self
                .read(&events)
                .and_then(|text| stat_field(&text, "frozen"));
            if !still || frozen == Some(1) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    fn switch_on(&mut self, controller: &str) {
        // From the top down to every folder that holds programs.
        let mut folders = vec![String::new()];
        for program in self.programs() {
            let mut at = 0;
            while let Some(slash) = program.path[at..].find('/') {
                at += slash + 1;
                let folder = program.path[..at - 1].to_string();
                if !folders.contains(&folder) {
                    folders.push(folder);
                }
            }
        }
        folders.sort_by_key(|folder| folder.matches('/').count() + usize::from(!folder.is_empty()));
        for folder in folders {
            let path = self.file(&folder, "cgroup.subtree_control");
            let on = self
                .read(&path)
                .is_some_and(|text| text.split_whitespace().any(|name| name == controller));
            if !on {
                let _ = write(&path, &format!("+{controller}"));
            }
        }
    }

    fn look(&mut self, process: Pid) -> Option<Look> {
        let folder = self.proc.join(process.pid.to_string());
        let stat = self.read(&folder.join("stat"))?;
        if parse_stat(&stat)?.id != process {
            return None;
        }
        let state = stat[stat.rfind(')')? + 1..].split_whitespace().next()?;
        // A dead one whose parent has not looked yet has given everything back.
        if matches!(state, "Z" | "X") {
            return None;
        }
        let status = self.read(&folder.join("status"))?;
        let waiting = ["SigPnd", "ShdPnd"].iter().any(|name| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
                .is_some_and(|signals| signals & TO_END != 0)
        });
        Some(Look {
            stopped: matches!(state, "T" | "t"),
            asked_to_end: waiting,
        })
    }

    fn send(&mut self, process: Pid, signal: Signal) -> bool {
        // The descriptor stands for one process: its number may go to another
        // one between the look and the signal.
        let Some(pidfd) = open_pid(process.pid) else {
            return false;
        };
        if self.look(process).is_none() {
            return false;
        }
        let signal = match signal {
            Signal::Stop => libc::SIGSTOP,
            Signal::Continue => libc::SIGCONT,
            Signal::End => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // SAFETY: an open pidfd, a signal's number, no info and no flags.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                std::os::fd::AsRawFd::as_raw_fd(&pidfd),
                signal,
                std::ptr::null::<libc::c_void>(),
                0,
            )
        };
        sent == 0
    }

    fn nice(&mut self, process: Pid, steps: i32) -> bool {
        if self.look(process).is_none() {
            return false;
        }
        let folder = self.proc.join(process.pid.to_string()).join("task");
        let Ok(threads) = fs::read_dir(folder) else {
            return false;
        };
        let mut moved = false;
        for thread in threads.flatten() {
            let Some(id) = thread
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<libc::id_t>().ok())
            else {
                continue;
            };
            // SAFETY: plain numbers; a thread that ended answers an error.
            unsafe {
                *libc::__errno_location() = 0;
                let nice = libc::getpriority(libc::PRIO_PROCESS, id);
                if nice == -1 && *libc::__errno_location() != 0 {
                    continue;
                }
                let nice = (nice + steps).clamp(-20, 19);
                moved |= libc::setpriority(libc::PRIO_PROCESS, id, nice) == 0;
            }
        }
        moved
    }
}

fn open_pid(pid: u32) -> Option<OwnedFd> {
    let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 1)?;
    // SAFETY: pidfd_open takes a pid and flags and answers a new descriptor
    // or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = RawFd::try_from(fd).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: the descriptor was just made and belongs to nobody else.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn a_process_is_read_whatever_its_name() {
        let line = "4321 (a) b (c) R 17 4321 4321 34816 4321 4194304 10 0 0 0 250 50 0 0 20 0 3 0 987654 1000 200";
        let process = parse_stat(line).unwrap();
        assert_eq!(process.name, "a) b (c");
        assert_eq!((process.id.pid, process.id.started), (4321, 987_654));
        assert_eq!((process.parent, process.ticks), (17, 300));
        assert!(process.terminal && !process.waiting);
        assert_eq!(process.threads, 3);
        assert!(parse_stat("nonsense").is_none());
        assert!(parse_stat("1 (x) R").is_none());
    }

    #[test]
    fn pressure_and_traffic_are_read() {
        let stall = parse_stall(
            "some avg10=12.50 avg60=1.00 avg300=0.10 total=123\nfull avg10=3.25 avg60=0.00 avg300=0.00 total=45\n",
        )
        .unwrap();
        assert_eq!((stall.some, stall.full, stall.full_us), (12.5, 3.25, 45));
        // The processor's file of older kernels has one line.
        let stall = parse_stall("some avg10=1.00 avg60=0 avg300=0 total=9\n").unwrap();
        assert_eq!((stall.some, stall.full), (1.0, 0.0));
        assert!(parse_stall("").is_none());

        let busy = parse_busy_disks(
            " 259       0 nvme0n1 2007422 1542191 106703059 607452 2809928 3263947 466144754 17905519 0 2283152 18618557 56030 0 148930320 25358 165661 80226\n 252 0 dm-0 1 2 3 4 5 6 7 8 9 10 11\nrubbish\n 8 0 sda 1\n",
        );
        assert_eq!(busy, [((259, 0), 2_283_152), ((252, 0), 10)].into());

        let disks = parse_traffic(
            "259:0 rbytes=100 wbytes=200 rios=3 wios=4 dbytes=0 dios=0\n7:1 rbytes=9 wbytes=9 rios=9 wios=9\n8:16 \nrubbish\n",
        );
        assert_eq!(disks.len(), 2, "loop devices are left out");
        assert_eq!(
            disks[&(259, 0)],
            Traffic {
                read: 100,
                written: 200,
                reads: 3,
                writes: 4
            }
        );
        assert_eq!(disks[&(8, 16)], Traffic::default());
    }

    #[test]
    fn cached_files_are_not_needed() {
        let stat = "anon 500\nfile 400\nshmem 50\nfile_mapped 90\ninactive_file 200\nactive_file 150\nslab_reclaimable 40\nslab 60\n";
        let program = needs(1000, stat);
        assert_eq!((program.memory, program.mapped), (610, 40));
        assert_eq!(needs(100, stat).memory, 0);
    }

    /// A copy of a small server's trees.
    pub fn server() -> (tempfile::TempDir, Kernel) {
        let dir = tempfile::tempdir().unwrap();
        let put = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        put(
            "proc/meminfo",
            "MemTotal: 4000 kB\nMemFree: 100 kB\nMemAvailable: 1000 kB\nSwapTotal: 500 kB\nSwapFree: 300 kB\n",
        );
        put(
            "proc/pressure/memory",
            "some avg10=7.00 avg60=0 avg300=0 total=1\nfull avg10=6.00 avg60=0 avg300=0 total=2\n",
        );
        put("proc/loadavg", "0.1 0.2 0.3 2/345 678\n");
        put("proc/sys/kernel/threads-max", "31000\n");
        put("proc/sys/kernel/pid_max", "4194304\n");
        put("cg/cgroup.controllers", "cpu io memory pids\n");
        put("cg/cpu.stat", "usage_usec 5000000\nuser_usec 1\n");
        for (path, memory) in [
            ("init.scope", "10"),
            ("system.slice/nginx.service", "4096"),
            ("system.slice/dev-sda.swap", "1"),
            (
                "system.slice/system-postgresql.slice/postgresql@18-main.service",
                "8192",
            ),
            ("user.slice/user-0.slice/session-1.scope", "2048"),
            ("docker/abc", "77"),
            ("lxc/empty", "5"),
        ] {
            put(&format!("cg/{path}/memory.current"), memory);
            put(&format!("cg/{path}/cgroup.procs"), "");
        }
        put("cg/docker/abc/cgroup.procs", "42\n");
        put("cg/system.slice/nginx.service/cgroup.procs", "40\n41\n");
        put("cg/system.slice/nginx.service/sub/cgroup.procs", "43\n");
        put("cg/system.slice/nginx.service/memory.high", "max\n");
        put(
            "cg/system.slice/nginx.service/memory.stat",
            "inactive_file 1000\nactive_file 96\n",
        );
        put("cg/system.slice/nginx.service/memory.swap.current", "12");
        for (pid, parent) in [(40, 1), (41, 40), (43, 40)] {
            put(
                &format!("proc/{pid}/stat"),
                &format!(
                    "{pid} (nginx) S {parent} 1 1 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 {pid}00 0 0"
                ),
            );
            put(
                &format!("proc/{pid}/status"),
                "RssAnon:\t 5 kB\nRssShmem:\t1 kB\nVmSwap:\t2 kB\nSigPnd:\t0\nShdPnd:\t0000000000004000\n",
            );
        }
        let kernel = Kernel::new(dir.path().join("proc"), dir.path().join("cg"));
        (dir, kernel)
    }

    #[test]
    fn the_server_is_read() {
        let (_dir, mut kernel) = server();
        assert!(kernel.has_limits() && kernel.has_pressure());
        let host = kernel.host().unwrap();
        assert_eq!((host.total, host.available), (4000 * 1024, 1000 * 1024));
        assert_eq!((host.swap_total, host.swap_free), (500 * 1024, 300 * 1024));

        assert_eq!((host.tasks, host.tasks_max), (345, 31_000));
        assert_eq!(host.busy_us, 5_000_000);
        assert_eq!((host.memory.some, host.memory.full), (7.0, 6.0));
        assert_eq!(host.disk, Stall::default(), "no file, no waiting");

        let mut programs: Vec<(String, u64)> = kernel
            .programs()
            .into_iter()
            .map(|p| (p.path, p.memory))
            .collect();
        programs.sort();
        let expected = [
            ("docker/abc", 77),
            ("init.scope", 10),
            ("system.slice/nginx.service", 4096),
            (
                "system.slice/system-postgresql.slice/postgresql@18-main.service",
                8192,
            ),
            ("user.slice/user-0.slice/session-1.scope", 2048),
        ];
        assert_eq!(
            programs,
            expected.map(|(path, memory)| (path.to_string(), memory))
        );
        let nginx = "system.slice/nginx.service";
        let expected = Needs {
            memory: 3000,
            swapped: 12,
            mapped: 0,
        };
        assert_eq!(kernel.needs(nginx), Some(expected));
        let mut pids: Vec<u32> = kernel
            .processes(nginx, false)
            .iter()
            .map(|p| p.id.pid)
            .collect();
        pids.sort_unstable();
        assert_eq!(pids, [40, 41, 43], "those in folders below too");
        assert_eq!(kernel.processes(nginx, true)[0].memory, 8 * 1024);
    }

    #[test]
    fn limits_are_read_and_written() {
        let (dir, mut kernel) = server();
        let nginx = "system.slice/nginx.service";
        assert_eq!(kernel.limit(nginx, "memory.high").as_deref(), Some("max"));
        assert!(kernel.set(nginx, "memory.high", "1048576"));
        assert!(!kernel.set(nginx, "io.max", "8:0 rbps=max"), "no such file");
        kernel.write_aside().unwrap();
        assert!(kernel.set(nginx, "memory.high", "2097152"));
        assert!(!kernel.set(nginx, "memory.none", "1"));
        let file = dir.path().join("cg/system.slice/nginx.service/memory.high");
        for _ in 0..200 {
            if fs::read_to_string(&file).unwrap().starts_with("2097152") {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the thread did not write the limit");
    }

    #[test]
    fn a_unit_left_standing_still_goes_on() {
        let (dir, mut kernel) = server();
        let note = dir.path().join("still");
        let freeze = dir
            .path()
            .join("cg/system.slice/nginx.service/cgroup.freeze");
        fs::write(&freeze, "0").unwrap();
        kernel.note_still(note.clone());
        assert!(kernel.freeze("system.slice/nginx.service", true));
        assert_eq!(fs::read_to_string(&freeze).unwrap(), "1");
        // The guard is ended now; the next one starts.
        let mut next = Kernel::new(dir.path().join("proc"), dir.path().join("cg"));
        next.note_still(note.clone());
        assert_eq!(fs::read_to_string(&freeze).unwrap(), "0");
        assert!(!note.exists());
    }

    #[test]
    fn a_waiting_request_to_end_is_seen() {
        let (_dir, mut kernel) = server();
        let look = kernel
            .look(Pid {
                pid: 41,
                started: 4100,
            })
            .unwrap();
        assert!(look.asked_to_end && !look.stopped);
        let other = Pid {
            pid: 41,
            started: 1,
        };
        assert_eq!(kernel.look(other), None, "the number went to another one");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_program_is_paused_and_ended() {
        let mut kernel = Kernel::new("/proc", "/sys/fs/cgroup");
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let pid = parse_stat(&stat).unwrap().id;
        let wait = |kernel: &mut Kernel, stopped: bool| {
            (0..200).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(5));
                kernel.look(pid).is_some_and(|look| look.stopped == stopped)
            })
        };
        assert!(kernel.send(pid, Signal::Stop));
        assert!(wait(&mut kernel, true));
        assert!(kernel.send(pid, Signal::End), "waits while it stands still");
        assert!(kernel.look(pid).unwrap().asked_to_end);
        let nice = || -> i32 {
            let stat = fs::read_to_string(format!("/proc/{}/stat", pid.pid)).unwrap();
            let after = &stat[stat.rfind(')').unwrap()..];
            after.split_whitespace().nth(17).unwrap().parse().unwrap()
        };
        let before = nice();
        assert!(kernel.nice(pid, 5));
        assert_eq!(nice(), (before + 5).min(19), "the tests may run nicer too");
        assert!(kernel.send(pid, Signal::Continue));
        child.wait().unwrap();
        assert_eq!(kernel.look(pid), None);
        assert!(!kernel.send(pid, Signal::Kill));
    }
}

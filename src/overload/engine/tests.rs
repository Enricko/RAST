//! Whole crises on a server made of numbers.

use super::{
    super::{
        types::Order,
        world::{AtLimit, Device, Look, Program, Resource, Traffic},
    },
    *,
};

const GIB: u64 = 1024 * MIB;
const DISK: Device = (259, 0);
/// A volume on that disk, as LVM makes it.
const VOLUME: Device = (252, 0);
const TERMINAL: &str = "system.slice/terminal.service";
const SHOP: &str = "system.slice/shop.service";
const DATABASE: &str = "system.slice/database.service";

/// What a program does with a disk.
#[derive(Clone, Copy, PartialEq)]
enum Copies {
    Reads,
    /// Into the memory: the disk has it later.
    Writes,
    /// Past the memory, as some backups do.
    WritesAtOnce,
}

struct Program1 {
    process: Process,
    /// Memory it takes in a second, and where it stops.
    grows: u64,
    most: u64,
    /// Bytes it reads and writes in a second.
    copies: u64,
    how: Copies,
    /// Seconds of the processor that it takes for a gigabyte.
    cost: f64,
    /// The part of a tick it worked and the kernel did not count yet.
    worked: f64,
    /// Cores it keeps busy.
    busy: f64,
    stopped: bool,
    asked: bool,
    /// It ignores a request to end.
    stubborn: bool,
    nice: i32,
}

struct Unit {
    /// Files in memory: counted for the unit, and part of no process.
    files: u64,
    files_grow: u64,
    path: String,
    id: u64,
    limits: BTreeMap<String, String>,
    programs: Vec<Program1>,
    counted: AtLimit,
    waits: f64,
    disk: Traffic,
    /// What it wrote and no disk has yet.
    unwritten: u64,
    disk_waits: f64,
    disk_waited: u64,
    busy_us: u64,
    frozen: bool,
}

struct Server {
    now: f64,
    total: u64,
    /// Files the calm programs need, and whether the guard sees them: it does
    /// when they are mapped, and not when programs read them again and again.
    mapped: u64,
    unseen: bool,
    swap: u64,
    units: Vec<Unit>,
    wait_memory: f64,
    wait_disk: f64,
    waited_disk: u64,
    /// What a disk does in a second.
    disk: u64,
    /// The milliseconds it had something to do.
    disk_worked: f64,
    /// Its files are on a volume: the kernel counts all they do twice.
    volume: bool,
    /// This one waits for the disk to say how warm it is.
    asks_the_sensor: Option<&'static str>,
    busy_us: u64,
    next: u32,
    /// Every limit and signal, in order.
    log: Vec<String>,
}

fn limits() -> BTreeMap<String, String> {
    [
        ("memory.high", "max"),
        ("memory.max", "max"),
        ("memory.swap.max", "max"),
        ("pids.max", "4600"),
        ("cpu.max", "max 100000"),
    ]
    .map(|(file, value)| (file.to_string(), value.to_string()))
    .into()
}

impl Server {
    /// A server like a small rented one: a shop's page and its database, and
    /// a terminal with a shell.
    fn new() -> Self {
        let mut server = Self {
            now: 1000.0,
            total: 4 * GIB,
            mapped: 300 * MIB,
            unseen: false,
            swap: 0,
            units: Vec::new(),
            wait_memory: 0.0,
            wait_disk: 0.0,
            waited_disk: 0,
            disk: 100 * MIB,
            disk_worked: 0.0,
            volume: false,
            asks_the_sensor: None,
            busy_us: 0,
            next: 100,
            log: Vec::new(),
        };
        server.start(SHOP, 0, "shop", 200 * MIB);
        server.start(DATABASE, 0, "database", 200 * MIB);
        server.start(TERMINAL, 0, "terminal", 40 * MIB);
        server.start(TERMINAL, 1, "bash", 4 * MIB);
        server
    }

    /// Starts a program: `parent` counts within the unit, 0 for its first.
    fn start(&mut self, path: &str, parent: usize, name: &str, memory: u64) -> usize {
        self.next += 1;
        let pid = self.next;
        if !self.units.iter().any(|u| u.path == path) {
            self.units.push(Unit {
                files: 0,
                files_grow: 0,
                path: path.into(),
                id: u64::from(pid) + 5000,
                limits: limits(),
                programs: Vec::new(),
                counted: AtLimit::default(),
                waits: 0.0,
                disk: Traffic::default(),
                unwritten: 0,
                disk_waits: 0.0,
                disk_waited: 0,
                busy_us: 0,
                frozen: false,
            });
        }
        let started = (self.now * 100.0) as u64 + u64::from(pid);
        let unit = self.unit(path);
        let parent = match parent {
            0 => 1,
            n => unit.programs[n - 1].process.id.pid,
        };
        unit.programs.push(Program1 {
            process: Process {
                id: Pid { pid, started },
                parent,
                name: name.into(),
                memory,
                threads: 1,
                ticks: 0,
                terminal: false,
                session: 0,
                waiting: false,
            },
            grows: 0,
            most: u64::MAX,
            copies: 0,
            how: Copies::Reads,
            worked: 0.0,
            cost: 1.0,
            busy: 0.0,
            stopped: false,
            asked: false,
            stubborn: false,
            nice: 0,
        });
        unit.programs.len()
    }

    fn unit(&mut self, path: &str) -> &mut Unit {
        self.units.iter_mut().find(|u| u.path == path).unwrap()
    }

    fn program(&mut self, path: &str, name: &str) -> &mut Program1 {
        let programs = &mut self.unit(path).programs;
        programs
            .iter_mut()
            .find(|p| p.process.name == name)
            .unwrap()
    }

    fn limit_of(&mut self, path: &str, file: &str) -> String {
        self.unit(path).limits[file].clone()
    }

    fn used(&self) -> u64 {
        self.units.iter().map(Unit::memory).sum()
    }

    fn available(&self) -> u64 {
        // The kernel and everything else that is not a program: 300 MB.
        self.total.saturating_sub(self.used() + 300 * MIB)
    }

    /// Lets time pass.
    fn pass(&mut self, seconds: f64) {
        let mut left = seconds;
        while left > 0.0 {
            let step = left.min(0.05);
            left -= step;
            self.now += step;
            self.moment(step);
        }
    }

    fn moment(&mut self, step: f64) {
        let mut available = self.available();
        let mapped = self.mapped;
        let mut all_busy = 0.0;
        for unit in &mut self.units {
            let allowed = unit.allowed();
            let high = number(&unit.limits["memory.high"]).unwrap_or(u64::MAX);
            let max = number(&unit.limits["memory.max"]).unwrap_or(u64::MAX);
            let mut pushes = false;
            let mut has = unit.memory();
            let wants = ((unit.files_grow as f64 * step) as u64).min(available);
            let takes = if has + wants > high {
                pushes = true;
                wants / 100
            } else {
                wants
            };
            unit.files += takes;
            has += takes;
            available -= takes;
            for p in &mut unit.programs {
                if p.stopped || unit.frozen {
                    continue;
                }
                let wants = ((p.grows as f64 * step) as u64)
                    .min(p.most.saturating_sub(p.process.memory))
                    .min(available);
                // Past its ceiling it gets on at a hundredth of its speed.
                let takes = if has + wants > high {
                    pushes = true;
                    wants / 100
                } else {
                    wants
                };
                if has + takes > max {
                    unit.counted.killed += 1;
                    p.asked = true;
                    p.process.memory = 0;
                    continue;
                }
                p.process.memory += takes;
                has += takes;
                available -= takes;
                let busy = p.busy * allowed;
                p.process.ticks += (busy * step * 100.0) as u64;
                unit.busy_us += (busy * step * 1e6) as u64;
                all_busy += busy;
            }
            if pushes {
                unit.counted.pushed += 1;
            }
            let waits = if pushes { 100.0 } else { 0.0 };
            unit.waits += (waits - unit.waits) * (step / 10.0).min(1.0);
            unit.programs
                .retain(|p| !(p.asked && !p.stopped && !p.stubborn));
        }
        self.busy_us += (all_busy.min(4.0) * step * 1e6) as u64;

        // Without room for their files the calm programs wait for them.
        let lack = mapped.saturating_sub(available) as f64 / mapped.max(1) as f64;
        self.wait_memory += (lack * 100.0 - self.wait_memory) * (step / 10.0).min(1.0);

        // Everybody gets what the disk has left; who asks for little waits
        // behind who asks for much.
        let limit = |u: &Unit, word: &str| -> u64 {
            let line = u.limits.get("io.max");
            line.and_then(|line| line.split(word).nth(1)?.split(' ').next()?.parse().ok())
                .unwrap_or(u64::MAX)
        };
        let wants = |u: &Unit, how: Copies| -> f64 {
            let programs = u.programs.iter().filter(|p| !p.stopped && p.how == how);
            let all: u64 = programs.map(|p| p.copies).sum();
            all as f64 * u.allowed()
        };
        // A disk takes what is written as fast as it can, or as the writer
        // may; a gigabyte of it waits in the memory at most.
        let reads = |u: &Unit| wants(u, Copies::Reads).min(limit(u, "rbps=") as f64);
        let writes = |u: &Unit| (limit(u, "wbps=") as f64).min(u.unwritten as f64 / step);
        let at_once = |u: &Unit| wants(u, Copies::WritesAtOnce).min(limit(u, "wbps=") as f64);
        let mut all = 0.0;
        for unit in &mut self.units {
            let adds = (wants(unit, Copies::Writes) * step) as u64;
            let adds = adds.min(GIB.saturating_sub(unit.unwritten));
            unit.unwritten += adds;
            all += reads(unit) + writes(unit) + at_once(unit);
            let did = (reads(unit) + at_once(unit)) * step + adds as f64;
            let asked: u64 = unit.programs.iter().map(|p| p.copies).sum();
            for p in unit.programs.iter_mut().filter(|p| p.copies > 0) {
                let part = did * p.copies as f64 / asked as f64;
                let took = part / GIB as f64 * p.cost;
                unit.busy_us += (took * 1e6) as u64;
                p.worked += took * 100.0;
                p.process.ticks += p.worked as u64;
                p.worked -= p.worked.floor();
            }
        }
        let full = all / self.disk as f64;
        self.disk_worked += full.min(1.0) * step * 1000.0;
        // Who needs a disk in order, as Docker does for each container, waits
        // until it has everything that anybody wrote.
        let behind = self.units.iter().any(|u| {
            let speed = (limit(u, "wbps=") as f64).min(self.disk as f64);
            u.unwritten as f64 / speed > 2.0
        });
        let mut waits = if full >= 0.9 || behind { 60.0 } else { 0.0 };
        for unit in &mut self.units {
            let (read, written) = (reads(unit) * step, writes(unit) * step / full.max(1.0));
            unit.unwritten -= written as u64;
            let written = written + at_once(unit) * step;
            unit.disk.read += read as u64;
            unit.disk.reads = unit.disk.read / 65536;
            unit.disk.written += written as u64;
            unit.disk.writes = unit.disk.written / 65536;
            let asks = self.asks_the_sensor == Some(unit.path.as_str());
            let waits = if asks { 100.0 } else { waits };
            if read + written > 0.0 || asks {
                unit.disk_waits += (waits - unit.disk_waits) * (step / 10.0).min(1.0);
                unit.disk_waited += (waits / 100.0 * step * 1e6) as u64;
            }
        }
        if self.asks_the_sensor.is_some() {
            waits = f64::max(waits, 75.0);
        }
        self.wait_disk += (waits - self.wait_disk) * (step / 10.0).min(1.0);
        self.waited_disk += (waits / 100.0 * step * 1e6) as u64;
    }
}

impl Unit {
    fn memory(&self) -> u64 {
        let programs: u64 = self.programs.iter().map(|p| p.process.memory).sum();
        programs + self.files
    }

    /// The processors it may use.
    fn processors(&self) -> f64 {
        let (most, period) = self.limits["cpu.max"].split_once(' ').unwrap();
        number(most).map_or(f64::MAX, |most| {
            most as f64 / period.parse::<f64>().unwrap()
        })
    }

    /// The share that its programs get of what they need of the processor.
    fn allowed(&self) -> f64 {
        let programs = self.programs.iter().filter(|p| !p.stopped);
        let needs: f64 = programs
            .map(|p| p.busy + p.copies as f64 / GIB as f64 * p.cost)
            .sum();
        (self.processors() / needs.max(1e-9)).min(1.0)
    }
}

impl World for Server {
    fn host(&mut self) -> Option<Host> {
        let memory = self
            .units
            .iter()
            .map(|u| u.waits)
            .fold(self.wait_memory, f64::max);
        Some(Host {
            total: self.total,
            available: self.available(),

            swap_total: self.swap,
            swap_free: self.swap,
            cpus: 4,
            busy_us: self.busy_us,
            tasks: self.units.iter().map(|u| u.programs.len() as u64).sum(),
            tasks_max: 31_000,
            memory: Stall {
                some: memory,
                full: memory,
                full_us: 0,
            },
            disk: Stall {
                some: self.wait_disk,
                full: self.wait_disk,
                full_us: self.waited_disk,
            },
        })
    }

    fn programs(&mut self) -> Vec<Program> {
        self.units
            .iter()
            .map(|u| Program {
                path: u.path.clone(),
                id: u.id,
                memory: u.memory(),
            })
            .collect()
    }

    fn id(&mut self, path: &str) -> Option<u64> {
        self.units.iter().find(|u| u.path == path).map(|u| u.id)
    }

    fn needs(&mut self, path: &str) -> Option<Needs> {
        let seen = path == DATABASE && !self.unseen;
        let mapped = if seen { self.mapped } else { 0 };
        Some(Needs {
            memory: self.unit(path).memory(),
            swapped: 0,
            mapped: mapped.min(self.available()),
        })
    }

    fn stall(&mut self, path: &str, of: Resource) -> Option<Stall> {
        let calm = self.wait_memory;
        let unit = self.unit(path);
        Some(match of {
            Resource::Memory => Stall {
                some: unit.waits.max(calm),
                full: unit.waits.max(calm),
                full_us: 0,
            },
            Resource::Disk => Stall {
                some: unit.disk_waits,
                full: unit.disk_waits,
                full_us: unit.disk_waited,
            },
        })
    }

    fn busy_us(&mut self, path: &str) -> Option<u64> {
        Some(self.unit(path).busy_us)
    }

    fn traffic(&mut self, path: &str) -> Option<BTreeMap<Device, Traffic>> {
        let traffic = self.unit(path).disk;
        let mut disks = BTreeMap::from([(DISK, traffic)]);
        if self.volume {
            disks.insert(VOLUME, traffic);
        }
        Some(disks)
    }

    fn unwritten(&mut self, path: &str) -> Option<u64> {
        Some(self.unit(path).unwritten)
    }

    fn busy_disks(&mut self) -> BTreeMap<Device, u64> {
        let worked = self.disk_worked as u64;
        [(DISK, worked), (VOLUME, worked)].into()
    }

    fn tasks(&mut self, path: &str) -> Option<u64> {
        Some(self.unit(path).programs.len() as u64)
    }

    fn processes(&mut self, path: &str, _memory: bool) -> Vec<Process> {
        let programs = &self.unit(path).programs;
        programs.iter().map(|p| p.process.clone()).collect()
    }

    fn at_limit(&mut self, path: &str) -> Option<AtLimit> {
        Some(self.unit(path).counted)
    }

    fn limit(&mut self, path: &str, file: &str) -> Option<String> {
        self.unit(path).limits.get(file).cloned()
    }

    fn set(&mut self, path: &str, file: &str, value: &str) -> bool {
        self.log.push(format!("{file}={value}"));
        let limits = &mut self.unit(path).limits;
        if file != "io.max" && !limits.contains_key(file) {
            return false;
        }
        limits.insert(file.into(), value.into());
        true
    }

    fn freeze(&mut self, path: &str, still: bool) -> bool {
        self.unit(path).frozen = still;
        true
    }

    fn switch_on(&mut self, _controller: &str) {}

    fn look(&mut self, process: Pid) -> Option<Look> {
        self.units
            .iter()
            .flat_map(|u| &u.programs)
            .find(|p| p.process.id == process)
            .map(|p| Look {
                stopped: p.stopped,
                asked_to_end: p.asked && p.stopped,
            })
    }

    fn send(&mut self, process: Pid, signal: Signal) -> bool {
        for unit in &mut self.units {
            let Some(at) = unit.programs.iter().position(|p| p.process.id == process) else {
                continue;
            };
            let p = &mut unit.programs[at];
            self.log.push(format!("{signal:?} {}", p.process.name));
            match signal {
                Signal::Stop => p.stopped = true,
                Signal::Continue => p.stopped = false,
                Signal::End => p.asked = true,
                Signal::Kill => {
                    unit.programs.remove(at);
                }
            }
            return true;
        }
        false
    }

    fn nice(&mut self, process: Pid, steps: i32) -> bool {
        for p in self.units.iter_mut().flat_map(|u| &mut u.programs) {
            if p.process.id == process {
                p.nice += steps;
            }
        }
        true
    }
}

/// The guard on that server.
struct Play {
    server: Server,
    engine: Engine,
    next: f64,
    /// The guard itself has to wait this long each time.
    late: f64,
}

impl Play {
    fn new(server: Server) -> Self {
        let mut play = Self {
            next: server.now,
            late: 0.0,
            server,
            engine: Engine::new(Orders::default(), 0),
        };
        play.run(10.0);
        play
    }

    fn run(&mut self, seconds: f64) {
        let end = self.server.now + seconds;
        while self.next < end {
            let wait = self.next - self.server.now;
            self.server.pass(wait);
            let wall = (self.server.now * 1000.0) as i64;
            let wait = self.engine.tick(&mut self.server, self.next, wall);
            assert!((0.05..=5.0).contains(&wait), "{wait}");
            self.next += wait + self.late;
        }
        let left = end - self.server.now;
        self.server.pass(left);
    }

    fn whats(&self) -> Vec<What> {
        self.engine.events.iter().map(|e| e.what).collect()
    }

    fn order(&mut self, wish: Wish) {
        let hold = self.engine.shown()[0].id;
        let orders = Orders {
            format: 1,
            orders: vec![Order {
                seq: self.engine.done + 1,
                hold,
                wish,
            }],
            ..Orders::default()
        };
        self.engine.follow(&mut self.server, orders);
    }

    /// A test in the terminal that takes 400 MB a second.
    fn leak(&mut self) {
        self.server.start(TERMINAL, 2, "node", 50 * MIB);
        self.server.program(TERMINAL, "node").grows = 400 * MIB;
    }
}

#[test]
fn a_calm_server_is_left_alone_and_seldom_looked_at() {
    let mut play = Play::new(Server::new());
    play.run(300.0);
    assert!(play.server.log.is_empty(), "{:?}", play.server.log);
    assert!(play.engine.events.is_empty() && play.engine.held.is_empty());
    // A big program that stays as it is, and one that grows and ends.
    play.server.start(SHOP, 1, "cache", GIB);
    play.run(120.0);
    assert!(play.engine.events.is_empty());
    let started = (play.server.now, play.next);
    play.run(60.0);
    assert!(play.next - started.1 >= 59.0);
}

#[test]
fn a_leak_in_a_terminal_is_paused_before_anybody_waits() {
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(60.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    assert!(!play.server.program(TERMINAL, "bash").stopped);
    assert!(play.server.available() > play.server.mapped);
    assert!(play.server.wait_memory < 1.0, "{}", play.server.wait_memory);
    assert_eq!(play.whats(), [What::Began], "told once");
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Paused));
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "node");
    // Its neighbours have room above what the unit has.
    let has = play.server.unit(TERMINAL).memory();
    let high = number(&play.server.limit_of(TERMINAL, "memory.high")).unwrap();
    assert!(high >= has + 64 * MIB, "{high} {has}");
}

#[test]
fn a_paused_program_goes_on_when_there_is_memory_again() {
    let mut play = Play::new(Server::new());
    play.server.start(SHOP, 1, "import", 1200 * MIB);
    play.leak();
    play.server.program(TERMINAL, "node").most = 2500 * MIB;
    play.run(60.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    // The import is done: what the test still needs is there.
    play.server
        .unit(SHOP)
        .programs
        .retain(|p| p.process.name != "import");
    play.run(20.0);
    assert!(!play.server.program(TERMINAL, "node").stopped);
    play.run(90.0);
    assert_eq!(play.whats(), [What::Began, What::Eased]);
    assert!(play.engine.shown().is_empty());
    let node = play.server.program(TERMINAL, "node").process.memory;
    assert!(node >= 2499 * MIB, "it got all it wanted: {node}");
}

#[test]
fn a_leak_that_goes_on_is_paused_longer_each_time() {
    let mut play = Play::new(Server::new());
    play.server.start(SHOP, 1, "import", 1200 * MIB);
    play.leak();
    play.run(30.0);
    let first = play.server.program(TERMINAL, "node").process.memory;
    play.server
        .unit(SHOP)
        .programs
        .retain(|p| p.process.name != "import");
    play.run(60.0);
    let node = play.server.program(TERMINAL, "node");
    assert!(node.stopped && node.process.memory > first + 500 * MIB);
    let at = play
        .engine
        .position(play.engine.holding(Kind::Memory)[0], Kind::Memory);
    let Stage::Paused { since, until } = play.engine.held[at.unwrap()].stage else {
        panic!("not paused")
    };
    assert!((until - since - 20.0).abs() < 0.01, "{}", until - since);
}

#[test]
fn an_administrator_ends_the_program_and_the_limits_go() {
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(30.0);
    play.order(Wish::End);
    play.run(15.0);
    assert_eq!(play.server.unit(TERMINAL).programs.len(), 2);
    assert_eq!(play.whats(), [What::Began, What::Ended]);
    play.run(70.0);
    assert!(play.engine.held.is_empty());
    assert_eq!(play.server.unit(TERMINAL).limits, limits(), "as before");

    // One that does not listen is killed.
    let mut play = Play::new(Server::new());
    play.leak();
    play.server.program(TERMINAL, "node").stubborn = true;
    play.run(30.0);
    play.order(Wish::End);
    play.run(5.0);
    assert!(play.engine.shown()[0].ending);
    play.run(10.0);
    assert_eq!(play.whats(), [What::Began, What::Ended]);
    assert!(play.server.log.contains(&"Kill node".to_string()));
}

#[test]
fn an_administrator_lets_it_go_on() {
    let mut play = Play::new(Server::new());
    play.leak();
    // It stops growing when the others still have what they need.
    play.server.program(TERMINAL, "node").most = 2900 * MIB;
    play.run(30.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    let hold = play.engine.shown()[0].id;
    let orders = Orders {
        format: 1,
        free: vec![("terminal.service".into(), i64::MAX)],
        orders: vec![Order {
            seq: 1,
            hold,
            wish: Wish::Free,
        }],
        ..Orders::default()
    };
    play.engine.follow(&mut play.server, orders);
    assert!(!play.server.program(TERMINAL, "node").stopped);
    assert_eq!(play.server.unit(TERMINAL).limits, limits());
    play.run(60.0);
    assert_eq!(play.whats(), [What::Began, What::Freed]);
    assert!(!play.server.program(TERMINAL, "node").stopped);
    assert!(play.engine.shown().is_empty());
    assert_eq!(play.engine.done, 1);

    // It wants the last of it: it is paused after all, before the kernel has
    // to end it, and stays so, whatever the orders say.
    play.server.program(TERMINAL, "node").most = u64::MAX;
    play.server.program(TERMINAL, "node").grows = 4000 * MIB;
    play.run(20.0);
    let left = play.server.available();
    assert!((100 * MIB..500 * MIB).contains(&left), "{left}");
    assert_eq!(play.whats(), [What::Began, What::Freed, What::Began]);
    assert!(play.server.program(TERMINAL, "node").stopped);
    let same = play.engine.orders.clone();
    play.engine.follow(&mut play.server, same);
    play.run(10.0);
    assert_eq!(play.engine.shown().len(), 1);
    // Until an administrator lets it go on once more.
    let again = Orders {
        format: 1,
        free: vec![("terminal.service".into(), i64::MAX - 1)],
        ..Orders::default()
    };
    play.engine.follow(&mut play.server, again);
    assert!(!play.server.program(TERMINAL, "node").stopped);
}

#[test]
fn closing_the_terminal_ends_a_paused_program() {
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(30.0);
    play.server.program(TERMINAL, "node").asked = true;
    play.run(5.0);
    assert_eq!(play.server.unit(TERMINAL).programs.len(), 2);
    assert_eq!(play.whats(), [What::Began, What::Gone]);
}

#[test]
fn a_service_that_leaks_itself_is_held_and_not_paused() {
    let mut play = Play::new(Server::new());
    play.server.program(SHOP, "shop").grows = 300 * MIB;
    play.run(60.0);
    let shop = play.server.program(SHOP, "shop");
    assert!(!shop.stopped);
    assert!(play.server.available() > play.server.mapped);
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Ceiling));
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "shop");
    let high = number(&play.server.limit_of(SHOP, "memory.high")).unwrap();
    let max = number(&play.server.limit_of(SHOP, "memory.max")).unwrap();
    assert!(max > high, "the kernel's end comes after the ceiling");
    // The restarted service starts without limits.
    let unit = play.server.unit(SHOP);
    (unit.id, unit.limits) = (9999, limits());
    unit.programs[0].process.memory = 100 * MIB;
    unit.programs[0].grows = 0;
    play.run(10.0);
    assert_eq!(play.whats(), [What::Began, What::Gone]);
    assert_eq!(play.server.unit(SHOP).limits, limits());
}

#[test]
fn others_that_wait_stop_a_slow_leak_too() {
    let mut server = Server::new();
    // A database that reads 900 MB of files again and again: they count as
    // available, and nothing says that it needs them.
    (server.mapped, server.unseen) = (900 * MIB, true);
    let mut play = Play::new(server);
    play.leak();
    play.server.program(TERMINAL, "node").grows = 60 * MIB;
    play.run(60.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    let left = play.server.available();
    assert!(left > 600 * MIB, "it was stopped by the waiting: {left}");
    // What it learned holds for the next one too.
    play.order(Wish::End);
    play.run(20.0);
    play.leak();
    play.run(40.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    assert!(play.server.available() > left);
}

#[test]
fn a_units_own_limits_stay_and_return() {
    let mut play = Play::new(Server::new());
    let own = |server: &mut Server, value: &str| {
        let limits = &mut server.unit(TERMINAL).limits;
        limits.insert("memory.high".into(), value.into());
    };
    // Its own ceiling is far lower: the guard leaves it.
    own(&mut play.server, "1073741824");
    play.leak();
    play.run(30.0);
    assert_eq!(play.server.limit_of(TERMINAL, "memory.high"), "1073741824");
    assert!(play.engine.shown().is_empty());

    // systemd writes its own limits again: the guard's return …
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(30.0);
    own(&mut play.server, "max");
    play.run(5.0);
    let high = play.server.limit_of(TERMINAL, "memory.high");
    assert!(number(&high).is_some());
    // … and one that somebody chose meanwhile comes back in the end.
    own(&mut play.server, "9663676416");
    play.run(5.0);
    assert_eq!(play.server.limit_of(TERMINAL, "memory.high"), high);
    play.engine.release(&mut play.server);
    assert_eq!(play.server.limit_of(TERMINAL, "memory.high"), "9663676416");
    assert!(!play.server.program(TERMINAL, "node").stopped);
}

#[test]
fn programs_that_are_never_limited_are_not() {
    let mut play = Play::new(Server::new());
    let never = Orders {
        format: 1,
        never: vec!["terminal.service".into()],
        ..Orders::default()
    };
    play.engine.follow(&mut play.server, never);
    play.leak();
    play.run(30.0);
    assert!(play.engine.shown().is_empty());
    assert_eq!(play.server.unit(TERMINAL).limits, limits());

    let mut server = Server::new();
    server.start("system.slice/ssh.service", 0, "sshd", 10 * MIB);
    let mut play = Play::new(server);
    play.server
        .program("system.slice/ssh.service", "sshd")
        .grows = 400 * MIB;
    play.run(30.0);
    let ssh = play.server.unit("system.slice/ssh.service");
    assert_eq!(ssh.limits, limits());
}

#[test]
fn many_programs_that_fill_the_memory_together_are_told() {
    let mut server = Server::new();
    for n in 0..11 {
        server.start(
            &format!("system.slice/site{n}.service"),
            0,
            "site",
            290 * MIB,
        );
    }
    server.mapped = 600 * MIB;
    let mut play = Play::new(server);
    play.run(60.0);
    assert_eq!(play.whats(), [What::Crowded]);
    assert_eq!(play.engine.events[0].biggest.len(), 3);
    assert!(play.engine.shown().is_empty());
}

#[test]
fn a_new_guard_takes_the_limits_over() {
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(30.0);
    let held = serde_json::to_string(&play.engine.held).unwrap();
    let events: Vec<Event> = play.engine.events.iter().cloned().collect();
    let mut engine = Engine::new(Orders::default(), play.engine.seq);
    let held: Vec<Held> = serde_json::from_str(&held).unwrap();
    assert!(!held.is_empty());
    engine.adopt(&mut play.server, held, events);
    play.engine = engine;
    play.run(10.0);
    assert!(play.server.program(TERMINAL, "node").stopped);
    assert_eq!(play.engine.shown().len(), 1);
    assert_eq!(play.whats(), [What::Began]);
    play.engine.release(&mut play.server);
    assert!(!play.server.program(TERMINAL, "node").stopped);
    assert_eq!(play.server.unit(TERMINAL).limits, limits());

    // A unit that was restarted meanwhile has nothing to take over.
    let mut play = Play::new(Server::new());
    play.leak();
    play.run(30.0);
    let held = play.engine.held.clone();
    play.server.unit(TERMINAL).id = 4242;
    let mut engine = Engine::new(Orders::default(), 0);
    engine.adopt(&mut play.server, held, Vec::new());
    assert!(engine.held.is_empty());
}

#[test]
fn a_copy_that_others_wait_for_is_slowed_until_it_is_done() {
    let mut play = Play::new(Server::new());
    play.server.program(DATABASE, "database").copies = MIB;
    play.server.start(TERMINAL, 2, "cp", 4 * MIB);
    play.server.program(TERMINAL, "cp").copies = 400 * MIB;
    play.server.program(TERMINAL, "cp").process.waiting = true;
    play.run(30.0);
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Slowed));
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "cp");
    // Slower until the others are fine: the disk has 100 MB in a second.
    play.run(20.0);
    let shown = play.engine.shown();
    assert!(shown[0].limit < 100 * MIB, "{}", shown[0].limit);
    let waited = play.server.unit(DATABASE).disk_waited;
    play.run(10.0);
    assert_eq!(play.server.unit(DATABASE).disk_waited, waited);
    // The copy is done.
    play.server.program(TERMINAL, "cp").copies = 0;
    play.run(40.0);
    assert_eq!(play.whats(), [What::Began, What::Eased]);
    let line = play.server.limit_of(TERMINAL, "io.max");
    assert_eq!(line, "259:0 rbps=max wbps=max riops=max wiops=max");
}

/// An install in the terminal that writes 400 MB a second, while the database
/// works too.
fn install() -> Play {
    let mut play = Play::new(Server::new());
    play.server.program(DATABASE, "database").copies = MIB;
    play.server.start(TERMINAL, 2, "npm", 4 * MIB);
    let npm = play.server.program(TERMINAL, "npm");
    (npm.copies, npm.how) = (400 * MIB, Copies::Writes);
    play
}

#[test]
fn a_program_that_writes_is_slowed_where_it_writes() {
    let mut play = install();
    play.run(60.0);
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Slowed));
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "npm");
    assert!(shown[0].limit < 100 * MIB, "{}", shown[0].limit);
    // What it wrote is on the disk, and nobody waits for it.
    let waited = play.server.unit(DATABASE).disk_waited;
    play.run(10.0);
    assert_eq!(play.server.unit(DATABASE).disk_waited, waited);
    // The disk takes all of it as fast as it can.
    for line in &play.server.log {
        assert!(
            !line.contains("wbps=") || line.contains("wbps=max"),
            "{line}"
        );
    }
    assert!(play.server.limit_of(TERMINAL, "cpu.max") != "max 100000");
    // It is done, and has the processor again.
    play.server.program(TERMINAL, "npm").copies = 0;
    play.run(60.0);
    assert_eq!(play.whats(), [What::Began, What::Eased]);
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
}

#[test]
fn a_reader_that_begins_to_write_is_slowed_where_it_writes() {
    let mut play = Play::new(Server::new());
    play.server.program(DATABASE, "database").copies = MIB;
    play.server.start(TERMINAL, 2, "backup", 4 * MIB);
    play.server.program(TERMINAL, "backup").copies = 400 * MIB;
    play.server.program(TERMINAL, "backup").process.waiting = true;
    play.run(40.0);
    assert!(!play
        .server
        .limit_of(TERMINAL, "io.max")
        .contains("rbps=max"));
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    play.server.program(TERMINAL, "backup").how = Copies::Writes;
    play.run(60.0);
    assert_ne!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    let line = play.server.limit_of(TERMINAL, "io.max");
    assert_eq!(line, "259:0 rbps=max wbps=max riops=max wiops=max");
    play.engine.release(&mut play.server);
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
}

#[test]
fn a_program_that_writes_past_the_memory_gets_less_of_the_disk() {
    let mut play = install();
    play.server.program(TERMINAL, "npm").how = Copies::WritesAtOnce;
    play.server.program(TERMINAL, "npm").process.waiting = true;
    play.run(60.0);
    assert_eq!(play.engine.shown().len(), 1);
    assert!(!play
        .server
        .limit_of(TERMINAL, "io.max")
        .contains("wbps=max"));
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
}

#[test]
fn what_a_copy_left_to_write_holds_nobody() {
    for volume in [false, true] {
        // `cp` is done, and its shell would have to wait for the disk with it.
        let mut play = Play::new(Server::new());
        play.server.volume = volume;
        play.server.program(DATABASE, "database").copies = MIB;
        play.server.unit(TERMINAL).unwritten = GIB;
        // Somebody works in there, on something else.
        play.server.program(TERMINAL, "bash").busy = 0.5;
        play.run(60.0);
        assert!(play.server.unit(DATABASE).disk_waited > 0);
        assert!(play.server.log.is_empty() && play.engine.events.is_empty());

        // One that ends while it is slowed has the processor again before the
        // disk has everything, and is slowed no further.
        let mut play = install();
        (play.server.disk, play.server.volume) = (20 * MIB, volume);
        play.run(30.0);
        let held = play.server.limit_of(TERMINAL, "cpu.max");
        assert_ne!(held, "max 100000");
        play.server.program(TERMINAL, "npm").copies = 0;
        play.run(10.0);
        assert!(play.server.unit(TERMINAL).unwritten > 100 * MIB);
        assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), held);
        play.run(18.0);
        assert!(play.server.unit(TERMINAL).unwritten > 100 * MIB);
        assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    }
}

#[test]
fn a_writer_has_as_much_of_the_processor_as_its_share_takes() {
    let mut play = install();
    play.run(40.0);
    // Now it unpacks: that takes ten times as much of the processor.
    play.server.program(TERMINAL, "npm").cost = 10.0;
    play.run(20.0);
    let limit = play.engine.shown()[0].limit;
    let wrote = |play: &mut Play| {
        let unit = play.server.unit(TERMINAL);
        unit.disk.written + unit.unwritten
    };
    let before = wrote(&mut play);
    play.run(20.0);
    let does = (wrote(&mut play) - before) / 20;
    assert!(does >= limit * 6 / 10, "{does} of {limit}");
    assert_eq!(play.whats(), [What::Began]);

    // And no more of it than that.
    play.server.program(TERMINAL, "npm").cost = 1.0;
    play.run(20.0);
    let before = wrote(&mut play);
    play.run(20.0);
    let does = (wrote(&mut play) - before) / 20;
    assert!(does <= limit * 15 / 10, "{does} of {limit}");
    assert_eq!(play.whats(), [What::Began]);
}

#[test]
fn what_a_program_writes_and_takes_back_gives_it_no_more_turns() {
    // It writes the same file again and again: what a slow disk did not have
    // yet is gone each time.
    let mut play = install();
    play.server.disk = 20 * MIB;
    play.run(40.0);
    for _ in 0..30 {
        if play.server.unit(TERMINAL).unwritten > 300 * MIB {
            play.server.unit(TERMINAL).unwritten -= 150 * MIB;
        }
        for _ in 0..12 {
            play.run(1.0);
            // Its share is 7 MB a second: a hundredth of a processor.
            let has = play.server.unit(TERMINAL).processors();
            assert!(has < 0.02, "{has} at {}", play.server.now);
        }
        if play.server.unit(TERMINAL).unwritten < 300 * MIB {
            break;
        }
    }
}

#[test]
fn others_that_wait_by_fits_and_starts_are_helped_too() {
    // A page that is opened now and then, and is there in half a second.
    let mut play = install();
    play.server.program(DATABASE, "database").copies = 0;
    play.run(10.3);
    for _ in 0..2 {
        play.server.program(DATABASE, "database").copies = MIB;
        play.run(0.5);
        play.server.program(DATABASE, "database").copies = 0;
        play.run(6.5);
    }
    assert_ne!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
}

#[test]
fn what_follows_a_copy_has_the_processor_soon() {
    // `cp` and then `cc`, in the same terminal.
    let mut play = install();
    play.run(30.0);
    assert!(play.server.unit(TERMINAL).processors() < 0.1);
    play.server.program(TERMINAL, "npm").copies = 0;
    play.server.start(TERMINAL, 2, "cc", 100 * MIB);
    play.server.program(TERMINAL, "cc").busy = 3.0;
    play.run(14.0);
    assert!(play.server.unit(TERMINAL).processors() > 1.0);
    play.run(60.0);
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    assert!(play.engine.held.is_empty());
}

#[test]
fn a_guard_that_comes_late_holds_a_writer_too() {
    // When everything waits for the disk, the guard does, too.
    let mut play = install();
    play.late = 9.0;
    play.run(90.0);
    assert_ne!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
}

#[test]
fn a_program_with_a_limit_of_its_own_gets_that_back() {
    let mut play = install();
    let own = play
        .server
        .unit(TERMINAL)
        .limits
        .get_mut("cpu.max")
        .unwrap();
    *own = "20000 100000".into();
    play.run(60.0);
    assert!(play.server.unit(TERMINAL).processors() < 0.2);
    // However much it would need.
    play.server.program(TERMINAL, "npm").cost = 100.0;
    for _ in 0..60 {
        play.run(1.0);
        assert!(play.server.unit(TERMINAL).processors() <= 0.2);
    }
    play.server.program(TERMINAL, "npm").copies = 0;
    play.run(60.0);
    assert_eq!(play.server.limit_of(TERMINAL, "cpu.max"), "20000 100000");

    // And one on its disk is its owner's.
    let mut play = install();
    let own = "259:0 rbps=max wbps=90000000 riops=max wiops=max".to_string();
    let limits = &mut play.server.unit(TERMINAL).limits;
    limits.insert("io.max".into(), own.clone());
    play.run(60.0);
    assert_ne!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    play.server.program(TERMINAL, "npm").copies = 0;
    play.run(60.0);
    assert_eq!(play.server.limit_of(TERMINAL, "io.max"), own);
}

#[test]
fn a_limit_of_an_earlier_guard_is_measured_anew() {
    // One that slowed what the disk takes: others wait for that.
    let mut play = install();
    play.run(60.0);
    let mut held = serde_json::to_value(&play.engine.held).unwrap();
    for one in held.as_array_mut().unwrap() {
        let disk = one["disk"].as_object_mut().unwrap();
        for since_then in ["busy", "buffered", "limited"] {
            disk.remove(since_then);
        }
        one["ours"] = serde_json::json!({});
        one["before"] = serde_json::json!({});
    }
    let limits = &mut play.server.unit(TERMINAL).limits;
    limits.insert("cpu.max".into(), "max 100000".into());
    limits.insert(
        "io.max".into(),
        "259:0 rbps=4194304 wbps=5027802 riops=611 wiops=1224".into(),
    );
    let mut engine = Engine::new(Orders::default(), play.engine.seq);
    engine.adopt(
        &mut play.server,
        serde_json::from_value(held).unwrap(),
        Vec::new(),
    );
    play.engine = engine;
    play.run(60.0);
    let line = play.server.limit_of(TERMINAL, "io.max");
    assert_eq!(line, "259:0 rbps=max wbps=max riops=max wiops=max");
    assert_ne!(play.server.limit_of(TERMINAL, "cpu.max"), "max 100000");
    assert_eq!(play.engine.shown().len(), 1);
}

#[test]
fn the_named_program_is_the_one_that_is_ended() {
    let mut play = install();
    play.server.start(TERMINAL, 2, "editor", 40 * MIB);
    play.run(60.0);
    assert_eq!(play.engine.shown()[0].culprit.as_ref().unwrap().name, "npm");
    play.order(Wish::End);
    play.run(10.0);
    assert!(
        play.server.log.contains(&"End npm".to_string()),
        "{:?}",
        play.server.log
    );
    assert!(!play.server.log.contains(&"End editor".to_string()));
    assert_eq!(play.whats(), [What::Began, What::Ended]);
}

#[test]
fn a_copy_nobody_waits_for_runs_at_full_speed() {
    let mut play = Play::new(Server::new());
    play.server.start(TERMINAL, 2, "cp", 4 * MIB);
    play.server.program(TERMINAL, "cp").copies = 400 * MIB;
    play.run(60.0);
    assert!(play.server.log.is_empty() && play.engine.events.is_empty());
}

#[test]
fn waiting_for_a_sensor_of_the_disk_is_nobodys_fault() {
    // An SSD that takes a minute to say how warm it is: who asks waits for
    // the disk, as the kernel counts, although that has little to do.
    let mut play = Play::new(Server::new());
    play.server.program(SHOP, "shop").copies = MIB;
    play.server.asks_the_sensor = Some(SHOP);
    play.server.start(TERMINAL, 2, "make", 4 * MIB);
    play.server.program(TERMINAL, "make").copies = 60 * MIB;
    play.run(300.0);
    assert!(play.server.log.is_empty() && play.engine.events.is_empty());

    // A copy the database waits for is slowed all the same, and goes on when
    // the database is fine.
    play.server.program(TERMINAL, "make").copies = 0;
    play.server.program(DATABASE, "database").copies = MIB;
    play.server.start(TERMINAL, 2, "cp", 4 * MIB);
    play.server.program(TERMINAL, "cp").copies = 400 * MIB;
    play.server.program(TERMINAL, "cp").process.waiting = true;
    play.run(40.0);
    assert_eq!(play.engine.shown()[0].culprit.as_ref().unwrap().name, "cp");
    play.server.program(TERMINAL, "cp").copies = 0;
    play.run(60.0);
    assert_eq!(play.whats(), [What::Began, What::Eased]);
}

#[test]
fn a_busy_program_lets_its_neighbours_go_first() {
    let mut play = Play::new(Server::new());
    play.server.start(TERMINAL, 2, "make", 4 * MIB);
    play.server.program(TERMINAL, "make").busy = 4.0;
    play.run(40.0);
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Yields));
    assert!(play.engine.events.is_empty(), "it loses nothing");
    assert_eq!(play.server.program(TERMINAL, "make").nice, 10);
    assert_eq!(play.server.program(TERMINAL, "bash").nice, 0);
    assert!(
        (9_000..=10_000).contains(&shown[0].used),
        "{}",
        shown[0].used
    );
    assert!(
        play.server.log.is_empty(),
        "between units the kernel is fair"
    );
    play.server.start(TERMINAL, 3, "cc", 4 * MIB);
    play.server.program(TERMINAL, "cc").nice = 10;
    play.server.program(TERMINAL, "make").busy = 0.5;
    play.run(40.0);
    assert!(play.engine.held.is_empty());
    assert_eq!(play.server.program(TERMINAL, "make").nice, 0);
    assert_eq!(play.server.program(TERMINAL, "cc").nice, 0);
}

#[test]
fn a_busy_site_and_a_database_at_work_are_left_alone() {
    // The shop is the service itself, and uses every core.
    let mut play = Play::new(Server::new());
    play.server.program(SHOP, "shop").busy = 4.0;
    play.run(60.0);
    assert!(play.engine.held.is_empty() && play.server.log.is_empty());

    // The database reads a lot, and the shop waits for the disk too.
    let mut play = Play::new(Server::new());
    play.server.program(DATABASE, "database").process.name = "mysqld".into();
    play.server.program(DATABASE, "mysqld").copies = 400 * MIB;
    play.server.program(SHOP, "shop").copies = MIB;
    play.run(60.0);
    assert!(play.engine.held.is_empty() && play.server.log.is_empty());
}

#[test]
fn a_big_program_that_stays_as_it_is_is_not_to_blame() {
    // A database that took half of the memory yesterday, right after the
    // server started.
    let mut play = Play::new(Server::new());
    play.server
        .start("system.slice/big.service", 0, "big", 2 * GIB);
    play.run(20.0 * 3600.0);
    assert!(play.engine.events.is_empty());
    // Many small ones fill the rest, slowly.
    for n in 0..11 {
        let site = format!("system.slice/site{n}.service");
        play.server.start(&site, 0, "site", 100 * MIB);
        play.run(120.0);
    }
    let big = play.server.unit("system.slice/big.service");
    assert_eq!(big.limits, limits());
    assert!(!play.whats().contains(&What::Began), "{:?}", play.whats());
}

#[test]
fn a_leak_over_a_day_is_one_too() {
    let mut play = Play::new(Server::new());
    play.server.program(SHOP, "shop").grows = 60 * 1024;
    play.run(20.0 * 3600.0);
    let shown = play.engine.shown();
    assert_eq!(shown.len(), 1, "{:?}", play.whats());
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "shop");
    assert!(play.server.available() > play.server.mapped);
}

#[test]
fn a_container_at_its_own_limit_is_no_lack_of_memory() {
    let mut server = Server::new();
    server.start("system.slice/docker-a.scope", 0, "app", 480 * MIB);
    server.start(SHOP, 1, "cache", 1900 * MIB);
    let mut play = Play::new(server);
    let app = play.server.unit("system.slice/docker-a.scope");
    app.limits
        .insert("memory.max".into(), (500 * MIB).to_string());
    app.waits = 80.0;
    app.limits
        .insert("memory.high".into(), (480 * MIB).to_string());
    app.programs[0].grows = MIB;
    play.run(120.0);
    assert!(play.server.unit("system.slice/docker-a.scope").waits > 50.0);
    assert!(play.whats().is_empty(), "{:?}", play.whats());
}

#[test]
fn a_service_with_many_threads_may_start_them() {
    let mut play = Play::new(Server::new());
    play.run(120.0);
    for _ in 0..20 {
        // Workers of an old server, no crowd of young ones.
        for _ in 0..200 {
            play.server.start(SHOP, 1, "worker", MIB / 8);
            let unit = play.server.unit(SHOP);
            unit.programs.last_mut().unwrap().process.id.started = 5;
        }
        play.run(0.5);
    }
    assert!(play.engine.held.is_empty() && play.server.log.is_empty());
}

#[test]
fn processes_that_start_each_other_are_stopped_all_at_once() {
    let mut play = Play::new(Server::new());
    // The shell is older than the crowd of its name.
    play.run(120.0);
    let mut parent = 2;
    for _ in 0..40 {
        for _ in 0..100 {
            parent = play.server.start(TERMINAL, parent, "bash", MIB / 4);
        }
        play.run(0.25);
    }
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Paused));
    assert_eq!(shown[0].kind, Kind::Processes);
    let paused = |play: &mut Play| {
        let programs = &play.server.unit(TERMINAL).programs;
        programs.iter().filter(|p| p.stopped).count()
    };
    assert!(paused(&mut play) >= 2900, "{}", paused(&mut play));
    assert!(!play.server.unit(TERMINAL).programs[1].stopped);
    let most = number(&play.server.limit_of(TERMINAL, "pids.max")).unwrap();
    assert!(most < 4600);
    play.order(Wish::End);
    play.run(5.0);
    assert_eq!(paused(&mut play), 0);
    assert_eq!(play.server.limit_of(TERMINAL, "pids.max"), "4600");
    assert_eq!(play.whats(), [What::Began, What::Ended]);
}

/// A shell in a terminal of its own.
fn shell(play: &mut Play) -> usize {
    let at = play.server.start(TERMINAL, 1, "bash", 4 * MIB);
    let process = &mut play.server.unit(TERMINAL).programs[at - 1].process;
    (process.session, process.terminal) = (process.id.pid, true);
    at
}

/// Starts a hundred more from the terminal of `shell`, by `parent`.
fn start_more(play: &mut Play, shell: usize, parent: usize, name: &str) {
    let session = play.server.unit(TERMINAL).programs[shell - 1]
        .process
        .session;
    for _ in 0..100 {
        let at = play.server.start(TERMINAL, parent, name, MIB / 8);
        let process = &mut play.server.unit(TERMINAL).programs[at - 1].process;
        (process.session, process.terminal) = (session, true);
    }
}

#[test]
fn the_terminal_beside_a_crowd_goes_on() {
    let mut play = Play::new(Server::new());
    // Both shells are as young as the crowd, and have its name.
    let (one, other) = (shell(&mut play), shell(&mut play));
    let mut parent = one;
    for _ in 0..30 {
        start_more(&mut play, one, parent, "bash");
        // They start each other.
        parent = play.server.unit(TERMINAL).programs.len();
        play.run(0.25);
    }
    assert_eq!(play.engine.shown()[0].way, Way::Paused);
    let stopped = |play: &mut Play, at: usize| play.server.unit(TERMINAL).programs[at - 1].stopped;
    assert!(!stopped(&mut play, other) && !stopped(&mut play, one));
    assert!(stopped(&mut play, one + 500));
    play.order(Wish::End);
    play.run(5.0);
    // Both shells are there, and nothing else but what was there before.
    assert_eq!(play.server.unit(TERMINAL).programs.len(), 4);
}

#[test]
fn a_shell_that_starts_a_crowd_stops_with_it() {
    // `while true; do sleep 100 & done`
    let mut play = Play::new(Server::new());
    let (one, other) = (shell(&mut play), shell(&mut play));
    for _ in 0..30 {
        start_more(&mut play, one, one, "sleep");
        play.run(0.25);
    }
    let shown = play.engine.shown();
    assert_eq!(shown[0].way, Way::Paused);
    assert_eq!(shown[0].culprit.as_ref().unwrap().name, "sleep");
    let programs = &play.server.unit(TERMINAL).programs;
    assert!(programs[one - 1].stopped && !programs[other - 1].stopped);
}

#[test]
fn a_service_that_starts_too_many_may_start_no_more() {
    let mut play = Play::new(Server::new());
    for _ in 0..30 {
        for _ in 0..100 {
            play.server.start(SHOP, 1, "worker", MIB / 8);
        }
        play.run(0.25);
    }
    let shown = play.engine.shown();
    assert_eq!(
        (shown[0].kind, shown[0].way),
        (Kind::Processes, Way::Counted)
    );
    assert!(!play.server.unit(SHOP).programs.iter().any(|p| p.stopped));
    let most = number(&play.server.limit_of(SHOP, "pids.max")).unwrap();
    assert!((2000..=3100).contains(&most), "{most}");
}

#[test]
fn a_database_is_held_late_and_never_stopped_or_ended() {
    // Alone in its unit, and beside others in a container.
    for beside in [false, true] {
        let mut server = Server::new();
        let path = "system.slice/docker-db.scope";
        if beside {
            server.start(path, 0, "supervisord", 10 * MIB);
            server.start(path, 1, "web", 50 * MIB);
        }
        server.start(path, usize::from(beside), "mysqld", 200 * MIB);
        let mut play = Play::new(server);
        play.server.program(path, "mysqld").grows = 100 * MIB;
        play.run(120.0);
        let shown = play.engine.shown();
        assert_eq!((shown.len(), shown[0].way), (1, Way::Ceiling));
        assert_eq!(shown[0].culprit.as_ref().unwrap().name, "mysqld");
        assert!(!play.server.unit(path).programs.iter().any(|p| p.stopped));
        assert_eq!(play.server.limit_of(path, "memory.max"), "max");
        // It got more than another program would have.
        let left = play.server.available();
        assert!((200 * MIB..500 * MIB).contains(&left), "{left}");
    }
}

#[test]
fn a_virtual_machine_is_never_ended() {
    let mut server = Server::new();
    server.start("machine.slice/vm.scope", 0, "qemu-system-x86", 200 * MIB);
    let mut play = Play::new(server);
    let vm = play
        .server
        .program("machine.slice/vm.scope", "qemu-system-x86");
    vm.grows = 200 * MIB;
    play.run(120.0);
    assert_eq!(play.engine.shown().len(), 1);
    let max = play.server.limit_of("machine.slice/vm.scope", "memory.max");
    assert_eq!(max, "max");
}

#[test]
fn others_do_not_pay_for_one_that_is_left_alone() {
    let mut server = Server::new();
    server.start("system.slice/docker.service", 0, "dockerd", 100 * MIB);
    let mut play = Play::new(server);
    // The shop takes a little meanwhile, as it does every morning.
    play.server.program(SHOP, "shop").grows = 4 * MIB;
    play.server.program(SHOP, "shop").most = 600 * MIB;
    let docker = play
        .server
        .program("system.slice/docker.service", "dockerd");
    docker.grows = 30 * MIB;
    play.run(150.0);
    assert!(play.server.available() < 100 * MIB, "it took everything");
    assert!(!play.whats().contains(&What::Began), "{:?}", play.whats());
    assert!(play.whats().contains(&What::Crowded));
    assert_eq!(play.server.unit(SHOP).limits, limits());
    let crowded = play.engine.events.back().unwrap();
    assert_eq!(crowded.biggest[0].0, "system.slice/docker.service");
}

#[test]
fn nobody_is_paused_for_files_in_memory() {
    // `cp` to /dev/shm, beside an assistant with 300 MB of its own.
    let mut server = Server::new();
    server.start(TERMINAL, 2, "claude", 300 * MIB);
    server.start(TERMINAL, 2, "cp", 2 * MIB);
    let mut play = Play::new(server);
    play.server.unit(TERMINAL).files_grow = 100 * MIB;
    play.run(60.0);
    let shown = play.engine.shown();
    assert_eq!((shown.len(), shown[0].way), (1, Way::Ceiling));
    assert_eq!(shown[0].culprit, None);
    assert!(!play
        .server
        .unit(TERMINAL)
        .programs
        .iter()
        .any(|p| p.stopped));
    assert!(play.server.available() > play.server.mapped);
}

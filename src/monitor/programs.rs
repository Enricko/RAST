//! Which program uses what: every service, container and signed-in account of
//! the server with its processor time, memory and disk, read from the control
//! group tree. RAST's service sees only its own processes in `/proc`, so a
//! list of processes would show little of the server.
//!
//! Nothing runs in the background. The window asks every few seconds, and
//! what a program used is counted from the last look to this one.

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use super::procfs;
use crate::{
    overload::{
        kernel::Kernel,
        names::{Containers, Program, Sort},
        service,
        world::{Device, World},
    },
    state::AppState,
};

/// Everyone who asks within this time gets the same look.
const TOGETHER: Duration = Duration::from_millis(1500);
/// What was counted longer ago says nothing about now.
const OLD: Duration = Duration::from_secs(30);
/// Between the two looks when there was none lately.
const APART: Duration = Duration::from_millis(700);
/// The most programs one answer lists.
const MOST: usize = 300;

/// What the kernel counted for a program since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counted {
    /// The kernel's number of its cgroup: a restarted program has another.
    id: u64,
    busy_us: u64,
    read: u64,
    written: u64,
}

/// What it holds right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Holds {
    memory: u64,
    swapped: u64,
    tasks: u64,
}

struct Look {
    at: Instant,
    cpus: u32,
    programs: HashMap<String, (Counted, Holds)>,
}

/// What a program uses.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Uses {
    /// Share of the whole server's processor, 0..=100.
    cpu: f64,
    read_per_sec: u64,
    write_per_sec: u64,
    holds: Holds,
}

/// The last look, for the next one, and the last answer.
#[derive(Default)]
pub struct Programs {
    last: tokio::sync::Mutex<Last>,
}

#[derive(Default)]
struct Last {
    look: Option<Look>,
    answer: Option<(Instant, Value)>,
}

impl std::fmt::Debug for Programs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Programs")
    }
}

impl Look {
    /// `counted_below` says whether a disk only passes its work on to others
    /// (a volume on a disk): the kernel counts it at both.
    fn take(world: &mut impl World, counted_below: impl Fn(Device) -> bool) -> Self {
        let cpus = world.host().map_or(1, |host| host.cpus.max(1));
        let mut below: HashMap<Device, bool> = HashMap::new();
        let mut programs = HashMap::new();
        for one in world.programs() {
            let mut counted = Counted {
                id: one.id,
                busy_us: world.busy_us(&one.path).unwrap_or(0),
                ..Counted::default()
            };
            for (device, traffic) in world.traffic(&one.path).unwrap_or_default() {
                if !*below.entry(device).or_insert_with(|| counted_below(device)) {
                    counted.read += traffic.read;
                    counted.written += traffic.written;
                }
            }
            let needs = world.needs(&one.path).unwrap_or_default();
            let holds = Holds {
                memory: needs.memory,
                swapped: needs.swapped,
                tasks: world.tasks(&one.path).unwrap_or(0),
            };
            programs.insert(one.path, (counted, holds));
        }
        Self {
            at: Instant::now(),
            cpus,
            programs,
        }
    }

    /// What each program used from `before` to this look, together for those
    /// that are one to people: every container of a web app, every session
    /// of an account.
    fn since(&self, before: &Self, containers: &Containers) -> Vec<(Program, Uses)> {
        let elapsed = self.at.saturating_duration_since(before.at).as_secs_f64();
        let per_sec = |bytes: u64| {
            if elapsed > 0.0 {
                (bytes as f64 / elapsed) as u64
            } else {
                0
            }
        };
        let mut used: HashMap<Program, Uses> = HashMap::new();
        for (path, (now, holds)) in &self.programs {
            // A program that began in between counts from nothing.
            let was = before.programs.get(path).map(|(was, _)| *was);
            let was = was.filter(|was| was.id == now.id).unwrap_or_default();
            let busy = now.busy_us.saturating_sub(was.busy_us) as f64 / 1e6;
            let uses = used.entry(Program::at(path, containers)).or_default();
            if elapsed > 0.0 {
                uses.cpu += busy / elapsed / f64::from(self.cpus) * 100.0;
            }
            uses.read_per_sec += per_sec(now.read.saturating_sub(was.read));
            uses.write_per_sec += per_sec(now.written.saturating_sub(was.written));
            uses.holds.memory += holds.memory;
            uses.holds.swapped += holds.swapped;
            uses.holds.tasks += holds.tasks;
        }
        let mut list: Vec<(Program, Uses)> = used.into_iter().collect();
        list.sort_by(|(a, x), (b, y)| {
            y.cpu
                .total_cmp(&x.cpu)
                .then_with(|| y.holds.memory.cmp(&x.holds.memory))
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }
}

/// Units whose name says little: the parts of RAST by what they do.
fn known_as(unit: &str) -> Option<&'static str> {
    Some(match unit {
        "rast.service" => "RAST",
        "rast-worker.service" => "RAST: Docker",
        "rast-domains.service" => "RAST: addresses of web apps",
        "rast-overload.service" => "RAST: overload protection",
        "rast-gpu-metrics.service" => "RAST: graphics readings",
        "init.scope" => "systemd",
        _ => return None,
    })
}

/// `None` where the kernel does not count per program.
async fn take() -> Option<Look> {
    tokio::task::spawn_blocking(|| {
        let mut kernel = Kernel::new("/proc", "/sys/fs/cgroup");
        kernel.has_limits().then(|| {
            Look::take(&mut kernel, |(major, minor)| {
                procfs::is_stacked(Path::new(&format!("/sys/dev/block/{major}:{minor}")))
            })
        })
    })
    .await
    .unwrap_or(None)
}

/// `GET /api/monitor/programs`, for administrators.
pub async fn view(state: &AppState) -> Value {
    let mut last = state.monitor.programs().last.lock().await;
    if let Some((at, answer)) = &last.answer {
        if at.elapsed() < TOGETHER {
            return answer.clone();
        }
    }
    let before = match last.look.take().filter(|look| look.at.elapsed() < OLD) {
        Some(look) => Some(look),
        None => {
            let look = take().await;
            if look.is_some() {
                tokio::time::sleep(APART).await;
            }
            look
        }
    };
    let (Some(before), Some(look)) = (before, take().await) else {
        // Linux without cgroup version 2, or another system.
        return json!({"available": false, "items": []});
    };
    let paths = look.programs.keys().map(String::as_str);
    let containers = service::names_of(state, paths).await;
    let found = look.since(&before, &containers);
    let limited = service::held(state, &containers);
    let mut items = Vec::new();
    for (program, uses) in found.into_iter().take(MOST) {
        let known = match program.sort {
            Sort::Service => known_as(&program.name),
            _ => None,
        };
        let label = match known {
            Some(name) => name.to_string(),
            None => program.label(state).await,
        };
        items.push(json!({
            "sort": program.sort,
            "name": program.name,
            "label": label,
            "cpuPercent": (uses.cpu.clamp(0.0, 100.0) * 100.0).round() / 100.0,
            "memoryBytes": uses.holds.memory,
            "swapBytes": uses.holds.swapped,
            "readBytesPerSec": uses.read_per_sec,
            "writeBytesPerSec": uses.write_per_sec,
            "tasks": uses.holds.tasks,
            "limited": limited.contains(&program),
        }));
    }
    let answer = json!({"available": true, "items": items});
    last.look = Some(look);
    last.answer = Some((Instant::now(), answer.clone()));
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn look(at: Instant, programs: &[(&str, u64, u64, u64)]) -> Look {
        let programs = programs.iter().map(|(path, id, busy_us, written)| {
            let counted = Counted {
                id: *id,
                busy_us: *busy_us,
                read: 0,
                written: *written,
            };
            let holds = Holds {
                memory: 100,
                swapped: 10,
                tasks: 3,
            };
            (path.to_string(), (counted, holds))
        });
        Look {
            at,
            cpus: 4,
            programs: programs.collect(),
        }
    }

    #[test]
    fn use_is_counted_between_two_looks() {
        let start = Instant::now();
        let shop = format!("system.slice/docker-{SHOP}.scope");
        let next = format!("system.slice/docker-{NEXT}.scope");
        let containers = Containers::from([
            (SHOP.to_string(), "rast-web-shop-7".to_string()),
            (NEXT.to_string(), "rast-web-shop-8".to_string()),
        ]);
        let before = look(
            start,
            &[
                ("system.slice/mysql.service", 1, 5_000_000, 1000),
                ("system.slice/nginx.service", 2, 9_000_000, 9000),
                (&shop, 3, 0, 0),
            ],
        );
        let after = look(
            start + Duration::from_secs(2),
            &[
                // Two of four processors, all the time.
                ("system.slice/mysql.service", 1, 9_000_000, 5000),
                // Restarted: it counts from nothing again.
                ("system.slice/nginx.service", 5, 800_000, 200),
                (&shop, 3, 400_000, 0),
                // A new release of the same web app.
                (&next, 6, 400_000, 0),
                ("user.slice/user-1000.slice/session-4.scope", 7, 0, 0),
                ("user.slice/user-1000.slice/user@1000.service", 8, 0, 0),
            ],
        );
        let used = after.since(&before, &containers);
        let of = |name: &str| {
            let found = used.iter().find(|(program, _)| program.name == name);
            found.unwrap_or_else(|| panic!("{name} in {used:?}")).1
        };
        assert_eq!(used[0].0.name, "mysql.service", "the busiest first");
        assert_eq!(of("mysql.service").cpu, 50.0);
        assert_eq!(of("mysql.service").write_per_sec, 2000);
        assert_eq!(of("nginx.service").cpu, 10.0);
        assert_eq!(of("nginx.service").write_per_sec, 100);
        assert_eq!(of("shop").cpu, 10.0, "both releases together");
        assert_eq!(of("shop").holds.memory, 200);
        assert_eq!(of("1000").holds.tasks, 6);
        assert_eq!(used.len(), 4);
        // Two looks in the same moment say nothing, and divide by nothing.
        assert_eq!(before.since(&before, &containers)[0].1.cpu, 0.0);
    }

    #[test]
    fn a_volume_on_a_disk_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("system.slice/copy.service");
        std::fs::create_dir_all(&unit).unwrap();
        for (file, text) in [
            ("memory.current", "9000\n"),
            ("memory.swap.current", "50\n"),
            ("memory.stat", "inactive_file 3000\nactive_file 2000\n"),
            ("cpu.stat", "usage_usec 77\n"),
            ("pids.current", "4\n"),
            (
                "io.stat",
                "8:0 rbytes=10 wbytes=700 rios=1 wios=1\n252:0 rbytes=10 wbytes=700 rios=1 wios=1\n",
            ),
        ] {
            std::fs::write(unit.join(file), text).unwrap();
        }
        let mut kernel = Kernel::new("/proc", dir.path());
        let look = Look::take(&mut kernel, |device| device == (252, 0));
        let (counted, holds) = look.programs["system.slice/copy.service"];
        assert_eq!((counted.read, counted.written), (10, 700));
        assert_eq!(counted.busy_us, 77);
        assert_eq!((holds.memory, holds.swapped, holds.tasks), (4000, 50, 4));
    }

    #[test]
    fn rasts_own_parts_say_what_they_do() {
        assert_eq!(known_as("rast.service"), Some("RAST"));
        assert_eq!(known_as("rast-app-agent.service"), None);
    }
}

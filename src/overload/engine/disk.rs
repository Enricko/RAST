//! Disk: the one program that keeps it busy while others wait gets a share
//! of what it did.

use serde::{Deserialize, Serialize};

use super::{
    super::world::{Device, Resource, Traffic},
    *,
};

/// Waiting for the disk (all at once, ten seconds, percent) that is trouble,
/// that is worth a look, and that is none.
const WAIT: f64 = 20.0;
const LOOKS: f64 = 5.0;
const CALM: f64 = 2.0;
/// The kernel's average follows seconds late: the same between two looks
/// that is worth a closer one, and that is trouble.
const LOOKS_NOW: f64 = 10.0;
const WAIT_NOW: f64 = 30.0;
/// Two looks at the traffic are this far apart; the first two closer, while
/// nobody is slowed yet and everybody waits.
const LOOK: f64 = 4.0;
const FIRST_LOOK: f64 = 2.0;
/// One of the others waits this share of the time: it suffers. And: it is
/// fine.
const SUFFERS: f64 = 10.0;
const FINE: f64 = 4.0;
/// Who waits for a disk waits while it has something to do. Waiting this much
/// longer, in percent of the time, is for something else: some SSDs take a
/// minute to say how warm they are, and the kernel counts that too.
const WITHOUT_IT: f64 = 15.0;
/// The one does this share of the traffic, in percent.
const MOST: u64 = 60;
/// It gets this share of what it did at first, and this one when another
/// program did little but wait.
const HALF: f64 = 0.5;
const LESS: f64 = 0.35;
const HARDLY_RUNS: f64 = 40.0;
/// What a slowed program can always do in a second.
const LEAST_BYTES: u64 = 4 * MIB;
const LEAST_TIMES: u64 = 100;
/// A program that hardly uses the disk this long is done.
const IDLE: f64 = 20.0;
/// A slowed program was not the reason: it is left alone this long.
const SPARED: f64 = 600.0;

#[derive(Debug, Default)]
pub(super) struct Watch {
    since: Option<f64>,
    /// When the waiting was last read, and all there was until then.
    waited: Option<(f64, u64)>,
    look: Option<(f64, HashMap<u64, Seen>)>,
    /// How long each disk had something to do until that look, and which
    /// share of the time between the last two, in percent.
    worked: BTreeMap<Device, u64>,
    busy: BTreeMap<Device, f64>,
    /// All the waiting until that look.
    waited_then: u64,
    /// Programs that were slowed for nothing, and until when they are left
    /// alone.
    spared: HashMap<u64, f64>,
}

impl Watch {
    pub(super) fn watching(&self) -> bool {
        self.since.is_some()
    }

    /// The share of the time, in percent, that everything waited since the
    /// last time this was asked.
    fn waited_lately(&mut self, now: f64, until_now: u64) -> f64 {
        let (then, before) = self
            .waited
            .replace((now, until_now))
            .unwrap_or((now, until_now));
        share(now - then, until_now.saturating_sub(before))
    }
}

/// `waited` microseconds of these seconds, in percent.
fn share(seconds: f64, waited: u64) -> f64 {
    if seconds < 0.2 {
        return 0.0;
    }
    waited as f64 / seconds / 10_000.0
}

/// What a program did so far, and how long it waited for a disk.
#[derive(Debug)]
struct Seen {
    path: String,
    traffic: BTreeMap<Device, Traffic>,
    waited: u64,
}

/// The same per second, waiting in percent.
#[derive(Debug)]
struct Did {
    path: String,
    traffic: BTreeMap<Device, Traffic>,
    waited: f64,
}

/// The one with most of the traffic, and what it did on the disks it fills.
struct Busiest {
    id: u64,
    weight: u64,
    measured: Vec<(Device, Traffic)>,
}

/// A slowed program.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Slowed {
    /// What it did in a second when nothing held it, on each disk it kept
    /// busy, and the share of that it may do.
    measured: Vec<(Device, Traffic)>,
    share: f64,
    /// How long the others waited then, in percent.
    others: f64,
    /// How often they waited again after it was let go faster: each time it
    /// takes longer until the next try.
    tries: u32,
    faster: bool,
    /// It hardly uses the disk since then.
    idle: Option<f64>,
}

fn bytes(traffic: &Traffic) -> u64 {
    traffic.read + traffic.written
}

fn times(traffic: &Traffic) -> u64 {
    traffic.reads + traffic.writes
}

/// How long the longest waiting of the others waited that use one of these
/// disks too, while it was as busy as they say. The server's own housekeeping
/// has time.
fn others_waited(
    did: &HashMap<u64, Did>,
    but: u64,
    disks: &[(Device, Traffic)],
    busy: &BTreeMap<Device, f64>,
) -> f64 {
    did.iter()
        .filter(|(id, other)| **id != but && !exempt::housekeeping(&other.path))
        .filter(|(_, other)| {
            disks.iter().any(|(disk, _)| {
                let busy = busy.get(disk).copied().unwrap_or(100.0);
                other.waited <= busy + WITHOUT_IT
                    && other.traffic.get(disk).is_some_and(|t| times(t) > 0)
            })
        })
        .map(|(_, other)| other.waited)
        .fold(0.0, f64::max)
}

impl Engine {
    pub(super) fn watch_disk(&mut self, w: &mut dyn World, host: &Host) {
        let held = self.holding(Kind::Disk);
        for cgroup in &held {
            if let Some(at) = self.position(*cgroup, Kind::Disk) {
                if self.watch_ending(w, at) {
                    self.held[at].shown = false;
                    self.lift(w, at, What::Ended);
                }
            }
        }
        // Without memory everybody reads code again and again: that is no
        // fault of the disk's users.
        let short_of_memory = host.memory.full >= WAIT / 2.0;
        let lately = self.disk.waited_lately(self.now, host.disk.full_us);
        let enough = if self.disk.watching() { CALM } else { LOOKS };
        if held.is_empty() && host.disk.full < enough && lately < LOOKS_NOW {
            self.disk.since = None;
            self.disk.look = None;
            return;
        }
        self.disk.since.get_or_insert(self.now);
        let apart = if held.is_empty() { FIRST_LOOK } else { LOOK };
        let last = self.disk.look.as_ref().map(|(at, _)| *at);
        if last.is_some_and(|at| self.now - at < apart) {
            return;
        }
        let before = std::mem::replace(&mut self.disk.waited_then, host.disk.full_us);
        let between = last.map_or(0.0, |at| {
            share(self.now - at, host.disk.full_us.saturating_sub(before))
        });
        let Some(did) = self.disk_look(w) else { return };
        for cgroup in held {
            if let Some(at) = self.position(cgroup, Kind::Disk) {
                self.adjust(w, at, &did);
            }
        }
        let waits = host.disk.full >= WAIT || between >= WAIT_NOW;
        if waits && !short_of_memory && self.holding(Kind::Disk).is_empty() {
            self.slow_down(w, host, &did);
        }
    }

    /// What every program did since the last look; none at the first.
    fn disk_look(&mut self, w: &mut dyn World) -> Option<HashMap<u64, Did>> {
        let mut look = HashMap::new();
        let programs = w.programs();
        for program in programs {
            let Some(traffic) = w.traffic(&program.path) else {
                continue;
            };
            let waited = w
                .stall(&program.path, Resource::Disk)
                .map_or(0, |stall| stall.full_us);
            look.insert(
                program.id,
                Seen {
                    path: program.path,
                    traffic,
                    waited,
                },
            );
        }
        if look.is_empty() {
            // Ubuntu starts without counting disk traffic for services.
            w.switch_on("io");
            self.disk.look = Some((self.now, look));
            return None;
        }
        let (then, before) = self.disk.look.take().unwrap_or_default();
        let seconds = (self.now - then).max(0.001);
        let worked = w.busy_disks();
        self.disk.busy = worked
            .iter()
            .filter_map(|(disk, now)| {
                let then = self.disk.worked.get(disk)?;
                Some((*disk, now.saturating_sub(*then) as f64 / seconds / 10.0))
            })
            .collect();
        self.disk.worked = worked;
        let a_second = |now: u64, then: u64| (now.saturating_sub(then) as f64 / seconds) as u64;
        let mut did = HashMap::new();
        for (id, seen) in &look {
            let Some(earlier) = before.get(id) else {
                continue;
            };
            let traffic = seen
                .traffic
                .iter()
                .map(|(disk, now)| {
                    let then = earlier.traffic.get(disk).copied().unwrap_or_default();
                    let rate = Traffic {
                        read: a_second(now.read, then.read),
                        written: a_second(now.written, then.written),
                        reads: a_second(now.reads, then.reads),
                        writes: a_second(now.writes, then.writes),
                    };
                    (*disk, rate)
                })
                .collect();
            did.insert(
                *id,
                Did {
                    path: seen.path.clone(),
                    traffic,
                    waited: a_second(seen.waited, earlier.waited) as f64 / 10_000.0,
                },
            );
        }
        self.disk.look = Some((self.now, look));
        (!did.is_empty()).then_some(did)
    }

    /// One program does most of the traffic while another one waits.
    fn slow_down(&mut self, w: &mut dyn World, host: &Host, did: &HashMap<u64, Did>) {
        let now = self.now;
        self.disk.spared.retain(|_, until| *until > now);
        let mut all: HashMap<Device, (u64, u64)> = HashMap::new();
        for (disk, rate) in did.values().flat_map(|d| &d.traffic) {
            let sum = all.entry(*disk).or_default();
            sum.0 += bytes(rate);
            sum.1 += times(rate);
        }
        let mut most: Option<Busiest> = None;
        for (id, one) in did {
            if self.spares(&one.path) || self.disk.spared.contains_key(id) {
                continue;
            }
            let busy: Vec<(Device, Traffic)> = one
                .traffic
                .iter()
                .filter(|(disk, rate)| {
                    let (all_bytes, all_times) = all[*disk];
                    let (b, t) = (bytes(rate), times(rate));
                    (b >= 5 * MIB && b * 100 >= all_bytes * MOST)
                        || (t >= 200 && t * 100 >= all_times * MOST)
                })
                .map(|(disk, rate)| (*disk, *rate))
                .collect();
            // A thousand small ones weigh as much as 16 MB.
            let weight: u64 = busy
                .iter()
                .map(|(_, rate)| bytes(rate) + times(rate) * 16 * 1024)
                .sum();
            if !busy.is_empty() && most.as_ref().is_none_or(|most| weight > most.weight) {
                most = Some(Busiest {
                    id: *id,
                    weight,
                    measured: busy,
                });
            }
        }
        let Some(Busiest { id, measured, .. }) = most else {
            return;
        };
        let others = others_waited(did, id, &measured, &self.disk.busy);
        if others < SUFFERS {
            return;
        }
        let path = &did[&id].path;
        // What others wait for is not slowed down.
        let processes = w.processes(path, false);
        if processes.iter().any(|p| exempt::database(&p.name)) {
            self.disk.spared.insert(id, now + SPARED);
            return;
        }
        let at = self.hold(id, path, Kind::Disk, Way::Slowed);
        self.held[at].hold.used = measured.iter().map(|(_, rate)| bytes(rate)).sum();
        self.held[at].stage = Stage::Held { since: now };
        self.held[at].disk = Slowed {
            measured,
            share: if others >= HARDLY_RUNS { LESS } else { HALF },
            others,
            ..Slowed::default()
        };
        if self.write_disk(w, at) {
            self.begin(at, host);
        } else {
            self.held.remove(at);
        }
    }

    /// Slower while others still wait, faster again when they are fine.
    fn adjust(&mut self, w: &mut dyn World, at: usize, did: &HashMap<u64, Did>) {
        let h = &self.held[at];
        let (id, share) = (h.cgroup, h.disk.share);
        let others = others_waited(did, id, &h.disk.measured, &self.disk.busy);
        let used = did.get(&id).map_or(0, |did| {
            h.disk
                .measured
                .iter()
                .filter_map(|(disk, _)| did.traffic.get(disk))
                .map(bytes)
                .sum()
        });
        self.uses(at, used, MIB);
        if self.held[at].hold.culprit.is_none() {
            // Slowed, it waits nearly all the time: that tells which one.
            let processes = w.processes(&self.held[at].hold.path, false);
            let family = family::find(&processes, |p| u64::from(p.waiting));
            self.blame(at, family.as_ref());
        }
        if used >= self.held[at].hold.limit / 3 {
            self.held[at].disk.idle = None;
        } else if self.now - *self.held[at].disk.idle.get_or_insert(self.now) >= IDLE {
            // It is done.
            self.lift(w, at, What::Eased);
            return;
        }
        if others >= SUFFERS * 0.8 {
            self.held[at].calm = None;
            let slowed = &mut self.held[at].disk;
            slowed.tries += u32::from(std::mem::take(&mut slowed.faster));
            if share > 0.1 {
                self.held[at].disk.share = (share * 0.6).max(0.1);
                self.write_disk(w, at);
            } else if others >= self.held[at].disk.others * 0.8 {
                // They wait as long as before: it is not because of this one.
                self.disk.spared.insert(id, self.now + SPARED);
                self.lift(w, at, What::Eased);
            }
            return;
        }
        if others >= FINE {
            self.held[at].calm = None;
            return;
        }
        let calm = *self.held[at].calm.get_or_insert(self.now);
        let tries = self.held[at].disk.tries.min(5);
        let patience = 25.0 * f64::from(2u32.pow(tries));
        if self.now - calm < patience {
            return;
        }
        self.held[at].calm = None;
        if share >= 1.0 {
            self.lift(w, at, What::Eased);
        } else {
            self.held[at].disk.share = share * 1.4;
            self.held[at].disk.faster = true;
            self.write_disk(w, at);
        }
    }

    /// Writes a slowed program's limits. Answers whether one is in force.
    fn write_disk(&mut self, w: &mut dyn World, at: usize) -> bool {
        let h = &mut self.held[at];
        let share = h.disk.share;
        // A copy that only wrote so far may read as much next: each direction
        // gets at least its half.
        let part = |one: u64, other: u64, least: u64| {
            if one + other < 2 * least {
                "max".to_string()
            } else {
                let measured = one.max((one + other) / 2);
                ((measured as f64 * share) as u64).max(least).to_string()
            }
        };
        let mut limit = 0;
        for ((major, minor), rate) in &h.disk.measured {
            let line = format!(
                "{major}:{minor} rbps={} wbps={} riops={} wiops={}",
                part(rate.read, rate.written, LEAST_BYTES),
                part(rate.written, rate.read, LEAST_BYTES),
                part(rate.reads, rate.writes, LEAST_TIMES),
                part(rate.writes, rate.reads, LEAST_TIMES),
            );
            if w.set(&h.hold.path, "io.max", &line) {
                limit += (bytes(rate) as f64 * share) as u64;
            }
        }
        h.hold.limit = limit;
        self.changed = true;
        limit > 0
    }

    pub(super) fn open_disk(&mut self, w: &mut dyn World, at: usize) {
        let h = &self.held[at];
        for ((major, minor), _) in &h.disk.measured {
            let line = format!("{major}:{minor} rbps=max wbps=max riops=max wiops=max");
            w.set(&h.hold.path, "io.max", &line);
        }
    }
}

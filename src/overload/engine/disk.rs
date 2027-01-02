//! Disk: the one program that keeps it busy while others wait gets a share
//! of what it did.
//!
//! One that reads gets less of the disk. What a program writes waits in the
//! memory as a rule, and the disk has it later: a limit on the disk would slow
//! only that, and whoever needs a disk in order waits until it has all that
//! anybody wrote, as Docker does for each container it starts. So a program
//! that writes gets less of the processor: as much as its share of what it
//! wrote takes, which is more when it unpacks than when it copies.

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
/// A program writes when this share of its traffic does, in percent, and into
/// the memory when this much of it waits there.
const WRITES: u64 = 25;
const WAITS_THERE: u64 = 16 * MIB;
/// What a slowed program always has of the processor in a second, and how
/// often its turn comes, in microseconds.
const LEAST_WORK: u64 = 10_000;
const ROUND: u64 = 100_000;
/// The disk still works on what a writer wrote before when that takes it
/// longer than this, in seconds.
const CATCHES_UP: u64 = 2;
/// Others wait as long as before, however little a slowed program does: after
/// this long it was not the reason.
const IN_VAIN: f64 = 20.0;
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
    /// When the look before that one was.
    before: f64,
    /// How long each disk had something to do until that look, and which
    /// share of the time between the last two, in percent.
    worked: BTreeMap<Device, u64>,
    busy: BTreeMap<Device, f64>,
    /// All the waiting until that look.
    waited_then: u64,
    /// Programs that were slowed for nothing, and until when they are left
    /// alone.
    spared: HashMap<u64, f64>,
    /// What programs wrote that waited in the memory, and when that was seen.
    unwritten: HashMap<u64, (f64, u64)>,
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

/// What a program did so far, how long it waited for a disk, and how long it
/// had the processor.
#[derive(Debug)]
struct Seen {
    path: String,
    traffic: BTreeMap<Device, Traffic>,
    waited: u64,
    busy: u64,
}

/// The same per second, waiting in percent.
#[derive(Debug)]
struct Did {
    id: u64,
    path: String,
    traffic: BTreeMap<Device, Traffic>,
    waited: f64,
    busy: u64,
}

/// What a program writes.
enum Writes {
    /// Nothing that matters, or past the memory.
    AtOnce,
    /// Into the memory, where it waits for a disk: this much in a second, if
    /// the last look knew it too.
    Later(Option<u64>),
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
    /// It writes into the memory: the processor is what it gets less of.
    #[serde(default)]
    buffered: bool,
    /// What it may have of the processor in a second, in microseconds; none
    /// in the notes of guards that did not look.
    #[serde(default)]
    turns: u64,
    /// Its disks have a limit of the guard's.
    #[serde(default = "yes")]
    limited: bool,
    /// What it read and wrote in a second until the last look.
    #[serde(skip)]
    did: Option<u64>,
    /// What each of its processes had of the processor until then.
    #[serde(skip)]
    ticks: HashMap<Pid, u64>,
    /// How long the others waited then, in percent.
    others: f64,
    /// How often they waited again after it was let go faster: each time it
    /// takes longer until the next try.
    tries: u32,
    faster: bool,
    /// It hardly uses the disk since then.
    idle: Option<f64>,
    /// It has the least there is since then, and nobody waits less for it.
    #[serde(default)]
    in_vain: Option<f64>,
}

/// Guards before this one limited the disks of every slowed program.
fn yes() -> bool {
    true
}

fn bytes(traffic: &Traffic) -> u64 {
    traffic.read + traffic.written
}

fn times(traffic: &Traffic) -> u64 {
    traffic.reads + traffic.writes
}

/// Whether a good part of this is writing.
fn writes<'a>(traffic: impl Iterator<Item = &'a Traffic>) -> bool {
    let (mut all, mut written) = ((0, 0), (0, 0));
    for rate in traffic {
        all = (all.0 + bytes(rate), all.1 + times(rate));
        written = (written.0 + rate.written, written.1 + rate.writes);
    }
    let most = |written: u64, all: u64| written > 0 && written * 100 >= all * WRITES;
    most(written.0, all.0) || most(written.1, all.1)
}

/// What was read and what was written in a second. A volume and the disk under
/// it count the same bytes: that is the larger one of them, and not their sum.
fn once<'a>(traffic: impl Iterator<Item = &'a Traffic>) -> (u64, u64) {
    traffic.fold((0, 0), |most, rate| {
        (most.0.max(rate.read), most.1.max(rate.written))
    })
}

/// The microseconds of the processor in a second that a `cpu.max` allows.
fn a_second(limit: &str) -> Option<u64> {
    let (most, period) = limit.trim().split_once(' ')?;
    let (most, period) = (number(most)?, number(period)?);
    Some((most as f64 * 1e6 / period.max(1) as f64) as u64)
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
        for cgroup in self.holding(Kind::Disk) {
            let Some(at) = self.position(cgroup, Kind::Disk) else {
                continue;
            };
            if self.watch_ending(w, at) {
                self.held[at].shown = false;
                self.lift(w, at, What::Ended);
            } else if self.held[at].disk.turns == 0 {
                // Of a guard that slowed what the disk takes from a writer.
                self.lift(w, at, What::Eased);
            } else {
                continue;
            }
            // What it did until now says nothing of the time from here.
            self.disk.look = None;
        }
        let held = self.holding(Kind::Disk);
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
        if !self.holding(Kind::Disk).is_empty() {
            return;
        }
        let Some(most) = self.busiest(&did) else {
            return;
        };
        // At each look, so that the one at which others suffer is enough.
        let writes = self.writes(w, &did[&most.id]);
        let waits = host.disk.full >= WAIT || between >= WAIT_NOW;
        if waits && !short_of_memory {
            self.slow_down(w, host, &did, most, &writes);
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
            let busy = w.busy_us(&program.path).unwrap_or(0);
            look.insert(
                program.id,
                Seen {
                    path: program.path,
                    traffic,
                    waited,
                    busy,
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
        self.disk.before = then;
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
                    id: *id,
                    path: seen.path.clone(),
                    traffic,
                    waited: a_second(seen.waited, earlier.waited) as f64 / 10_000.0,
                    busy: a_second(seen.busy, earlier.busy),
                },
            );
        }
        self.disk.look = Some((self.now, look));
        (!did.is_empty()).then_some(did)
    }

    /// The one program that does most of the traffic.
    fn busiest(&mut self, did: &HashMap<u64, Did>) -> Option<Busiest> {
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
        most
    }

    /// It is slowed down when another one waits.
    fn slow_down(
        &mut self,
        w: &mut dyn World,
        host: &Host,
        did: &HashMap<u64, Did>,
        most: Busiest,
        writes: &Writes,
    ) {
        let (id, measured, now) = (most.id, most.measured, self.now);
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
        let buffered = match *writes {
            Writes::AtOnce => false,
            // The next look tells how much.
            Writes::Later(None) => return,
            Writes::Later(Some(wrote)) => {
                if wrote < once(measured.iter().map(|(_, rate)| rate)).1 / 3 {
                    // Whoever wrote that is done: the disk only catches up.
                    return;
                }
                true
            }
        };
        let at = self.hold(id, path, Kind::Disk, Way::Slowed);
        self.held[at].hold.used = measured.iter().map(|(_, rate)| bytes(rate)).sum();
        self.held[at].stage = Stage::Held { since: now };
        let share = if others >= HARDLY_RUNS { LESS } else { HALF };
        self.held[at].disk = Slowed {
            buffered,
            turns: ((did[&id].busy as f64 * share) as u64).max(1),
            ticks: processes.iter().map(|p| (p.id, p.ticks)).collect(),
            measured,
            share,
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
            let processes = w.processes(&self.held[at].hold.path, false);
            let family = self.slowed_one(at, &processes);
            self.blame(at, family.as_ref());
        }
        let writes = did.get(&id).map(|did| self.writes(w, did));
        if let Some(Writes::Later(_)) = writes {
            if !self.held[at].disk.buffered {
                // It only read until now.
                self.held[at].disk.buffered = true;
                if self.write_disk(w, at) {
                    self.open_disk(w, at);
                }
            }
        }
        let waiting = others >= SUFFERS * 0.8;
        let slowed = &self.held[at].disk;
        let (mut does, mut may, mut works) = (used, self.held[at].hold.limit, false);
        if let (true, Some(did)) = (slowed.buffered, did.get(&id)) {
            // What the disk has of a writer may be from before.
            let (read, written) = once(did.traffic.values());
            does = match writes {
                Some(Writes::Later(Some(wrote))) => read + wrote,
                _ => read + written,
            };
            let (read, written) = once(slowed.measured.iter().map(|(_, rate)| rate));
            may = ((read + written) as f64 * slowed.share) as u64;
            works = did.busy >= slowed.turns / 10 * 7;
        }
        // Two looks have to agree: one that deletes what it just wrote seems
        // to do nothing for a moment.
        if let (true, Some(before)) = (works, self.held[at].disk.did) {
            let (least, most) = (does.min(before), does.max(before));
            let fit = if most < may / 4 * 3 {
                most
            } else if waiting && least > may / 4 * 5 {
                least
            } else {
                may
            };
            if fit != may {
                // It takes more of the processor for its share now, or less.
                let fit = (may as f64 / fit.max(1) as f64).clamp(1.0 / 3.0, 10.0);
                let slowed = &mut self.held[at].disk;
                slowed.turns = (slowed.turns as f64 * fit) as u64;
                self.write_disk(w, at);
            }
        }
        self.held[at].disk.did = Some(does);
        let done = does < may / 3 && !works;
        if !done {
            self.held[at].disk.idle = None;
        } else if self.now - *self.held[at].disk.idle.get_or_insert(self.now) >= IDLE {
            self.lift(w, at, What::Eased);
            return;
        }
        let in_vain = self.held[at].disk.in_vain.take();
        if waiting {
            self.held[at].calm = None;
            if self.held[at].disk.buffered && (done || self.catches_up(did.get(&id), does)) {
                return;
            }
            let slowed = &mut self.held[at].disk;
            slowed.tries += u32::from(std::mem::take(&mut slowed.faster));
            if share > 0.1 {
                self.give(w, at, (share * 0.6).max(0.1));
            } else if others >= slowed.others * 0.8 {
                // A writer's data reaches the disk in spells: one of them
                // tells nothing.
                let since = in_vain.unwrap_or(self.now);
                slowed.in_vain = Some(since);
                if self.now - since >= IN_VAIN {
                    self.disk.spared.insert(id, self.now + SPARED);
                    self.lift(w, at, What::Eased);
                }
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
            self.held[at].disk.faster = true;
            self.give(w, at, (share * 1.4).min(1.0));
        }
    }

    /// Whether the disk still works on what a writer wrote before: others wait
    /// for that, however little it does now.
    fn catches_up(&self, did: Option<&Did>, does: u64) -> bool {
        let Some(did) = did else { return false };
        let waits = self
            .disk
            .unwritten
            .get(&did.id)
            .map_or(0, |(_, waits)| *waits);
        let (_, written) = once(did.traffic.values());
        does < written && waits > written * CATCHES_UP
    }

    /// What a program writes, and whether that waits for a disk.
    fn writes(&mut self, w: &mut dyn World, did: &Did) -> Writes {
        if !writes(did.traffic.values()) {
            return Writes::AtOnce;
        }
        let (now, waits) = (self.now, w.unwritten(&did.path).unwrap_or(0));
        let Watch {
            before, unwritten, ..
        } = &mut self.disk;
        // From the same look as what it did since then.
        unwritten.retain(|_, (at, _)| *at >= *before);
        let before = unwritten.insert(did.id, (now, waits));
        if waits.max(before.map_or(0, |(_, waited)| waited)) < WAITS_THERE {
            return Writes::AtOnce;
        }
        let Some((then, waited)) = before.filter(|(then, _)| *then < now) else {
            return Writes::Later(None);
        };
        // What a disk has more, and what waits more.
        let (_, written) = once(did.traffic.values());
        let more = (waits as f64 - waited as f64) / (now - then);
        Writes::Later(Some((written as f64 + more).max(0.0) as u64))
    }

    /// The program inside the unit that is slowed: at the disk it waits
    /// nearly all the time, and at the processor it is the one that works.
    fn slowed_one(&self, at: usize, processes: &[Process]) -> Option<Family> {
        let slowed = &self.held[at].disk;
        let worked = |p: &Process| {
            let before = slowed.ticks.get(&p.id).copied().unwrap_or(0);
            p.ticks.saturating_sub(before)
        };
        let works = (slowed.buffered && !slowed.ticks.is_empty())
            .then(|| family::find(processes, worked))
            .flatten();
        works.or_else(|| family::find(processes, |p| u64::from(p.waiting)))
    }

    /// Another share for a slowed program.
    fn give(&mut self, w: &mut dyn World, at: usize, share: f64) {
        let slowed = &mut self.held[at].disk;
        slowed.turns = (slowed.turns as f64 * share / slowed.share) as u64;
        slowed.share = share;
        self.write_disk(w, at);
    }

    /// Writes a slowed program's limits. Answers whether one is in force.
    fn write_disk(&mut self, w: &mut dyn World, at: usize) -> bool {
        let done = if self.held[at].disk.buffered {
            self.work_less(w, at)
        } else {
            self.limit_disks(w, at)
        };
        let h = &mut self.held[at];
        let all: u64 = h.disk.measured.iter().map(|(_, rate)| bytes(rate)).sum();
        h.hold.limit = (all as f64 * h.disk.share) as u64;
        self.changed = true;
        done
    }

    /// It has its turns at the processor, and never more than its owner gives
    /// it.
    fn work_less(&mut self, w: &mut dyn World, at: usize) -> bool {
        let h = &self.held[at];
        let own = match h.before.get("cpu.max") {
            Some(before) => Some(before.clone()),
            None => w.limit(&h.hold.path, "cpu.max"),
        };
        let own = own.as_deref().and_then(a_second).unwrap_or(u64::MAX);
        let turns = h.disk.turns.max(LEAST_WORK).min(own);
        self.held[at].disk.turns = turns;
        let turns = format!("{} {ROUND}", turns * (ROUND / 1_000) / 1_000);
        if self.set(w, at, "cpu.max", turns.clone()) {
            return true;
        }
        w.switch_on("cpu");
        self.set(w, at, "cpu.max", turns)
    }

    /// It has its share of each disk it kept busy.
    fn limit_disks(&mut self, w: &mut dyn World, at: usize) -> bool {
        let h = &self.held[at];
        // A copy that only wrote so far may read as much next: each direction
        // gets at least its half.
        let part = |one: u64, other: u64, least: u64| {
            if one + other < 2 * least {
                "max".to_string()
            } else {
                let measured = one.max((one + other) / 2);
                ((measured as f64 * h.disk.share) as u64)
                    .max(least)
                    .to_string()
            }
        };
        let mut done = false;
        for ((major, minor), rate) in &h.disk.measured {
            let line = format!(
                "{major}:{minor} rbps={} wbps={} riops={} wiops={}",
                part(rate.read, rate.written, LEAST_BYTES),
                part(rate.written, rate.read, LEAST_BYTES),
                part(rate.reads, rate.writes, LEAST_TIMES),
                part(rate.writes, rate.reads, LEAST_TIMES),
            );
            done |= w.set(&h.hold.path, "io.max", &line);
        }
        self.held[at].disk.limited = done;
        done
    }

    pub(super) fn open_disk(&mut self, w: &mut dyn World, at: usize) {
        let h = &mut self.held[at];
        if !std::mem::take(&mut h.disk.limited) {
            return;
        }
        for ((major, minor), _) in &h.disk.measured {
            let line = format!("{major}:{minor} rbps=max wbps=max riops=max wiops=max");
            w.set(&h.hold.path, "io.max", &line);
        }
    }
}

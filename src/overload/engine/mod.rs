//! Which program is held, how, and for how long.
//!
//! Everything it sees and does goes through [`World`], so the tests play
//! whole crises through it. What it goes by was measured on a server with
//! 4 GB, 4 cores and a slow disk (2026-12-28):
//!
//! * **Memory** ([`memory`]). A program that leaks stops the whole server for
//!   as long as it runs: the kernel throws out the code of all the others
//!   again and again, which keeps it from ending the one. "Available" memory
//!   looks fine then, because that code counts as available; how long
//!   programs wait for memory tells. The kernel's `memory.high` stops growth
//!   at once and to within 5 %, but slows everybody in the unit; pausing the
//!   one program instead leaves its neighbours as fast as ever. A hard limit
//!   is worse than either: systemd stops the whole unit when the kernel ends
//!   one process of it.
//! * **Disk** ([`disk`]). A copy at full speed made a small database wait
//!   230 ms instead of 3; held at half its speed, 4 ms.
//! * **Processor** ([`processor`]). Services share it fairly by themselves.
//!   Pages beside a busy program *in the same service* took 2.2 s instead of
//!   43 ms, and 75 ms once it had a lower priority.
//! * **Processes** ([`processes`]). A program that starts itself again and
//!   again may start no more.
//!
//! Limits are written to the kernel's cgroup files and nowhere else. They are
//! gone with the unit, and the values from before return when the shortage is
//! over.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::{
    exempt,
    family::{self, Family},
    types::{Culprit, Event, Hold, Kind, Orders, Way, What, Wish, MAX_EVENTS},
    world::{Host, Needs, Pid, Process, Signal, Stall, World},
};

mod disk;
mod memory;
mod processes;
mod processor;
#[cfg(test)]
mod tests;

const MIB: u64 = 1 << 20;

/// Seconds between two looks while all is well.
const SELDOM: f64 = 2.0;
/// Growth counts over this long …
const LATELY: f64 = 15.0 * 60.0;
/// … and over a day, half: a slow leak is one too. A program that stays as
/// big as it was is none.
const A_DAY: f64 = 24.0 * 3600.0;
/// Files a program had mapped count this long.
const MAPPED_FOR: f64 = 600.0;
/// Programs are looked at this often while all is well.
const SURVEY_EVERY: f64 = 60.0;
/// A program can take this much memory in a second: the guard looks often
/// enough to see it four times before the end.
const FASTEST: f64 = 2048.0 * MIB as f64;
/// A program asked to end gets this long.
const TO_END: f64 = 8.0;

/// Values over the last seconds.
#[derive(Debug, Default)]
struct Series {
    points: VecDeque<(f64, u64)>,
}

impl Series {
    fn push(&mut self, now: f64, value: u64) {
        self.points.push_back((now, value));
        while self.points.len() > 2 && self.points.front().is_some_and(|(at, _)| now - at > 20.0) {
            self.points.pop_front();
        }
    }

    /// Growth per second, over at least `ago` seconds.
    fn per_second(&self, ago: f64) -> Option<f64> {
        let (now, last) = *self.points.back()?;
        let (then, first) = *self.points.iter().rev().find(|(at, _)| now - at >= ago)?;
        Some((last as f64 - first as f64) / (now - then).max(0.001))
    }
}

/// What is known of a program.
#[derive(Debug)]
struct Track {
    path: String,
    /// Memory it cannot give back, and what of it is in the swap.
    needs: u64,
    swapped: u64,
    /// Everything counted for it, cached files too.
    counted: u64,
    /// Files it had mapped lately: once memory is short, the kernel has
    /// thrown them out and they no longer show.
    mapped: f64,
    read: f64,
    /// It started after the guard: all it has, it took since.
    newborn: Option<f64>,
    lately: Readings,
    /// From when it had its first quarter of an hour to get going.
    a_day: Readings,
}

/// What a program had, over a while.
#[derive(Debug)]
struct Readings {
    points: VecDeque<(f64, u64)>,
    over: f64,
}

impl Readings {
    fn new(over: f64) -> Self {
        Self {
            points: VecDeque::new(),
            over,
        }
    }

    /// Keeps up to sixty of them.
    fn read(&mut self, now: f64, has: u64) {
        let last = self.points.back().map(|(at, _)| *at);
        if last.is_none_or(|at| now - at >= self.over / 60.0) {
            self.points.push_back((now, has));
        }
        while self
            .points
            .front()
            .is_some_and(|(at, _)| now - at > self.over)
        {
            self.points.pop_front();
        }
    }

    fn lowest(&self) -> Option<u64> {
        self.points.iter().map(|(_, has)| *has).min()
    }
}

impl Track {
    fn has(&self) -> u64 {
        self.needs + self.swapped
    }

    fn read(&mut self, now: f64, needs: Needs) {
        (self.needs, self.swapped) = (needs.memory, needs.swapped);
        let has = self.has();
        self.lately.read(now, has);
        if self.newborn.is_none_or(|at| now - at > LATELY) {
            self.a_day.read(now, has);
        }
    }

    /// How much it took.
    fn grown(&self, now: f64) -> u64 {
        let has = self.has();
        if self.newborn.is_some_and(|at| now - at <= LATELY) {
            return has;
        }
        let since = |readings: &Readings| has.saturating_sub(readings.lowest().unwrap_or(has));
        since(&self.lately).max(since(&self.a_day) / 2)
    }
}

/// A limit as the guard set it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Ours {
    value: String,
    at: f64,
    /// What it set before that: a limit on memory shows a moment later.
    earlier: Vec<String>,
}

/// Where a limit stands.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    /// It is there, the program far below it.
    Ready,
    /// It holds the program since then.
    Held { since: f64 },
    /// The one program stands still, at least until then.
    Paused { since: f64, until: f64 },
    /// The program was asked to end, by an administrator (`ordered`) or
    /// somebody else, and has until then.
    Ending { by: f64, ordered: bool },
}

/// A limit in force, with what it takes to undo it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Held {
    pub hold: Hold,
    cgroup: u64,
    /// It is worth telling; a ceiling far above a program is not.
    shown: bool,
    /// The limits' files: before, and as the guard set them.
    before: BTreeMap<String, String>,
    ours: BTreeMap<String, Ours>,
    stage: Stage,
    /// The one program inside the unit.
    family: Vec<Pid>,
    /// How far its niceness was moved.
    niceness: i32,
    /// All is well since then.
    calm: Option<f64>,
    memory: memory::Ceiling,
    disk: disk::Slowed,
}

/// The part of [`Held`] that undoes a limit. Every guard writes and reads it
/// this way.
#[derive(Deserialize)]
struct Undo {
    hold: Path,
    #[serde(default)]
    before: BTreeMap<String, String>,
    #[serde(default)]
    family: Vec<Pid>,
    #[serde(default)]
    niceness: i32,
}

#[derive(Deserialize)]
struct Path {
    path: String,
}

/// Lifts the limits in the notes of a guard whose notes are not understood
/// otherwise.
pub fn undo(w: &mut dyn World, notes: &serde_json::Value) {
    let held = notes.get("held").and_then(|held| held.as_array());
    for note in held.into_iter().flatten() {
        let Ok(undo) = Undo::deserialize(note) else {
            continue;
        };
        let path = &undo.hold.path;
        for (file, before) in &undo.before {
            w.set(path, file, before);
        }
        for line in w.limit(path, "io.max").unwrap_or_default().lines() {
            if let Some((disk, _)) = line.split_once(' ') {
                let open = format!("{disk} rbps=max wbps=max riops=max wiops=max");
                w.set(path, "io.max", &open);
            }
        }
        for process in undo.family {
            w.send(process, Signal::Continue);
            if undo.niceness != 0 {
                w.nice(process, -undo.niceness);
            }
        }
    }
}

/// How a paused program does.
enum Looks {
    Gone,
    /// Somebody closed its terminal or sent it a signal, which it can follow
    /// only when it runs.
    AskedToEnd,
    /// Somebody continued it by hand.
    Running,
    Paused,
}

pub struct Engine {
    orders: Orders,
    /// Programs an administrator let go on, until the server could not.
    used_up: HashSet<(String, i64)>,
    /// The last order carried out.
    pub done: u64,
    tracks: HashMap<u64, Track>,
    pub held: Vec<Held>,
    pub events: VecDeque<Event>,
    /// The number of the last event and of the last limit.
    pub seq: u64,
    now: f64,
    wall: i64,
    /// The first look: how programs grew before is not known.
    first: Option<f64>,
    /// When the programs were last looked at, and the memory left then.
    surveyed: Option<(f64, u64, u64)>,
    left: Series,
    memory: memory::Watch,
    disk: disk::Watch,
    processor: processor::Watch,
    processes: processes::Watch,
    /// Something in the state changed since [`Self::take_changed`].
    changed: bool,
}

fn number(limit: &str) -> Option<u64> {
    limit.trim().parse().ok()
}

fn percent(all: u64, share: u64) -> u64 {
    (u128::from(all) * u128::from(share) / 100) as u64
}

fn culprit(family: &Family) -> Culprit {
    Culprit {
        name: family.name.clone(),
        pid: family.members.first().map_or(0, |p| p.pid),
        processes: u32::try_from(family.members.len()).unwrap_or(u32::MAX),
    }
}

impl Engine {
    /// `seq`: the last event's number of the guard before this one.
    pub fn new(orders: Orders, seq: u64) -> Self {
        Self {
            orders,
            used_up: HashSet::new(),
            done: 0,
            tracks: HashMap::new(),
            held: Vec::new(),
            events: VecDeque::new(),
            seq,
            now: 0.0,
            wall: 0,
            first: None,
            surveyed: None,
            left: Series::default(),
            memory: memory::Watch::default(),
            disk: disk::Watch::default(),
            processor: processor::Watch::default(),
            processes: processes::Watch::default(),
            changed: true,
        }
    }

    /// Whether there is something new to write down, once.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The limits worth telling, the oldest first.
    pub fn shown(&self) -> Vec<Hold> {
        self.held
            .iter()
            .filter(|h| h.shown)
            .map(|h| h.hold.clone())
            .collect()
    }

    /// Takes over the limits of the guard before this one.
    pub fn adopt(&mut self, w: &mut dyn World, held: Vec<Held>, events: Vec<Event>) {
        for h in held {
            if w.id(&h.hold.path) == Some(h.cgroup) {
                self.held.push(h);
            }
        }
        self.events = events.into();
        self.changed = true;
    }

    /// What administrators chose, and what they ask for now.
    pub fn follow(&mut self, w: &mut dyn World, orders: Orders) {
        let wishes: Vec<_> = orders
            .orders
            .iter()
            .filter(|order| order.seq > self.done)
            .cloned()
            .collect();
        self.used_up.retain(|free| orders.free.contains(free));
        self.orders = orders;
        for order in wishes {
            self.done = self.done.max(order.seq);
            let Some(at) = self.held.iter().position(|h| h.hold.id == order.hold) else {
                continue;
            };
            match order.wish {
                Wish::Free => self.lift(w, at, What::Freed),
                Wish::End => self.end(w, at),
            }
        }
        // Programs that are no longer to be limited at all.
        let mut at = 0;
        while at < self.held.len() {
            let path = &self.held[at].hold.path;
            if self.spares(path) {
                self.lift(w, at, What::Freed);
            } else {
                at += 1;
            }
        }
        self.changed = true;
    }

    /// Lifts every limit: the guard ends.
    pub fn release(&mut self, w: &mut dyn World) {
        while !self.held.is_empty() {
            self.lift(w, 0, What::Eased);
        }
    }

    /// Never limited.
    fn exempt(&self, path: &str) -> bool {
        let never = &self.orders.never;
        exempt::always(path) || path.split('/').any(|name| never.iter().any(|n| n == name))
    }

    /// Not to be limited now.
    fn spares(&self, path: &str) -> bool {
        self.exempt(path) || self.let_go(path)
    }

    /// An administrator let it go on for a while.
    fn let_go(&self, path: &str) -> bool {
        self.free(path).next().is_some()
    }

    fn free<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a (String, i64)> {
        self.orders.free.iter().filter(move |free| {
            free.1 > self.wall
                && path.split('/').any(|name| name == free.0)
                && !self.used_up.contains(*free)
        })
    }

    /// One look at the server, and what follows from it. Answers how many
    /// seconds the next one can wait. `now` runs on while the server sleeps;
    /// `wall` is Unix milliseconds.
    pub fn tick(&mut self, w: &mut dyn World, now: f64, wall: i64) -> f64 {
        (self.now, self.wall) = (now, wall);
        let Some(host) = w.host() else { return 5.0 };
        self.first.get_or_insert(now);
        self.left.push(now, host.available + host.swap_free);

        let tight = self.tight(&host);
        let crowd = self.crowd(&host);
        if self.survey_due(&host, tight || crowd) {
            self.survey(w, &host, tight || crowd);
        }
        self.forget_gone(w);
        self.watch_memory(w, &host, tight);
        self.watch_disk(w, &host);
        self.watch_processor(w, &host);
        self.watch_processes(w, &host, crowd);
        self.keep(w);
        self.wait(&host, tight, crowd)
    }

    /// Seconds until the next look: seldom while all is well, and often
    /// enough to see the memory go before it is gone.
    fn wait(&self, host: &Host, tight: bool, crowd: bool) -> f64 {
        let left = host.available.saturating_sub(self.floor(host)).max(MIB) as f64;
        let speed = (-self.left.per_second(2.0).unwrap_or(0.0)).max(FASTEST);
        let mut wait = (left / speed / 4.0).clamp(0.25, SELDOM);
        if (tight && host.memory.full >= 1.0) || crowd {
            wait = wait.min(0.5);
        }
        if self.disk.watching() || self.processor.watching() {
            wait = wait.min(1.0);
        }
        for h in &self.held {
            wait = wait.min(match h.stage {
                Stage::Ready if h.memory.pushing.is_some() => 0.25,
                Stage::Ready => SELDOM,
                Stage::Ending { .. } => 0.5,
                Stage::Held { .. } if h.hold.kind == Kind::Memory => 0.5,
                Stage::Held { .. } => 1.0,
                // Somebody may end it or continue it by hand.
                Stage::Paused { since, .. } if self.now - since < 300.0 => 1.0,
                Stage::Paused { .. } => 2.0,
            });
        }
        wait
    }

    /// Whether to look at every program now: while all is well once a
    /// minute; when memory is short, as soon as some more of it is gone.
    fn survey_due(&self, host: &Host, close: bool) -> bool {
        let Some((at, available, swap)) = self.surveyed else {
            return true;
        };
        let age = self.now - at;
        if age >= SURVEY_EVERY {
            return true;
        }
        let holding = self
            .held
            .iter()
            .any(|h| h.hold.kind == Kind::Memory && h.stage != Stage::Ready);
        let moved = available.abs_diff(host.available) + swap.abs_diff(host.swap_free);
        close && (moved >= host.total / 200 || age >= if holding { 1.0 } else { 5.0 })
    }

    /// Reads every program's memory and forgets the ones that are gone.
    fn survey(&mut self, w: &mut dyn World, host: &Host, close: bool) {
        let now = self.now;
        let first = self.surveyed.is_none();
        self.surveyed = Some((now, host.available, host.swap_free));
        let programs = w.programs();
        let there: HashSet<u64> = programs.iter().map(|p| p.id).collect();
        self.tracks.retain(|id, _| there.contains(id));
        for program in programs {
            // A small one is not worth a closer look while it has to be quick:
            // all it has counts.
            let closely = !close || program.memory >= host.total / 100;
            let needs = closely.then(|| w.needs(&program.path)).flatten();
            let track = self.tracks.entry(program.id).or_insert_with(|| Track {
                path: String::new(),
                needs: 0,
                swapped: 0,
                counted: 0,
                mapped: 0.0,
                read: now,
                newborn: (!first).then_some(now),
                lately: Readings::new(LATELY),
                a_day: Readings::new(A_DAY),
            });
            track.path = program.path;
            track.counted = program.memory;
            if let Some(needs) = needs {
                let mapped = needs.mapped as f64;
                let faded = ((now - track.read) / MAPPED_FOR).clamp(0.0, 1.0);
                track.mapped = mapped.max(track.mapped + (mapped - track.mapped) * faded);
                track.read = now;
            }
            track.read(
                now,
                needs.unwrap_or(Needs {
                    memory: program.memory,
                    ..Needs::default()
                }),
            );
        }
    }

    /// Limits go with their units.
    fn forget_gone(&mut self, w: &mut dyn World) {
        let mut at = 0;
        while at < self.held.len() {
            let h = &self.held[at];
            if w.id(&h.hold.path) == Some(h.cgroup) {
                at += 1;
                continue;
            }
            let ordered = matches!(h.stage, Stage::Ending { ordered: true, .. });
            let gone = self.held.remove(at);
            self.tell(&gone, if ordered { What::Ended } else { What::Gone });
        }
    }

    // --------------------------------------------------------- telling

    fn event(&mut self, event: Event) {
        self.seq += 1;
        self.events.push_back(Event {
            seq: self.seq,
            at: self.wall,
            ..event
        });
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
        self.changed = true;
    }

    /// Tells what became of a limit that was worth telling. A program that
    /// gives way at the processor loses nothing: that is no event.
    fn tell(&mut self, held: &Held, what: What) {
        self.changed = true;
        if held.shown && held.hold.kind != Kind::Processor {
            self.event(Event::about(what, held.hold.clone()));
        }
    }

    /// From now on the limit is worth telling. An hour that an administrator
    /// gave the program is over with it.
    fn begin(&mut self, at: usize, host: &Host) {
        let free: Vec<_> = self.free(&self.held[at].hold.path).cloned().collect();
        self.used_up.extend(free);
        let h = &mut self.held[at];
        if h.shown {
            return;
        }
        h.shown = true;
        h.hold.since = self.wall;
        self.changed = true;
        if h.hold.kind != Kind::Processor {
            let hold = h.hold.clone();
            self.event(Event {
                total: host.total,
                left: host.available,
                ..Event::about(What::Began, hold)
            });
        }
    }

    /// Notes which program inside the unit it is about.
    fn blame(&mut self, at: usize, family: Option<&Family>) {
        let hold = &mut self.held[at].hold;
        let named = family.map(culprit);
        let apart = family.is_some_and(|family| family.apart);
        if hold.culprit != named || hold.apart != apart {
            (hold.culprit, hold.apart) = (named, apart);
            self.changed = true;
        }
    }

    /// Notes how much a held program uses now; what it had stays when it
    /// ends.
    fn uses(&mut self, at: usize, used: u64, step: u64) {
        let h = &mut self.held[at];
        let ending = matches!(h.stage, Stage::Ending { .. });
        if !ending && h.hold.used.abs_diff(used) >= step.max(1) {
            h.hold.used = used;
            self.changed |= h.shown;
        }
    }

    // --------------------------------------------------------- limits

    fn position(&self, cgroup: u64, kind: Kind) -> Option<usize> {
        self.held
            .iter()
            .position(|h| h.cgroup == cgroup && h.hold.kind == kind)
    }

    /// The cgroups with a limit of this kind.
    fn holding(&self, kind: Kind) -> Vec<u64> {
        self.held
            .iter()
            .filter(|h| h.hold.kind == kind)
            .map(|h| h.cgroup)
            .collect()
    }

    /// The limit on `cgroup` of this kind, a new one if there is none.
    fn hold(&mut self, cgroup: u64, path: &str, kind: Kind, way: Way) -> usize {
        if let Some(at) = self.position(cgroup, kind) {
            return at;
        }
        self.seq += 1;
        self.held.push(Held {
            hold: Hold {
                id: self.seq,
                path: path.to_string(),
                kind,
                way,
                since: self.wall,
                culprit: None,
                apart: false,
                used: 0,
                limit: 0,
                ending: false,
            },
            cgroup,
            shown: false,
            before: BTreeMap::new(),
            ours: BTreeMap::new(),
            stage: Stage::Ready,
            family: Vec::new(),
            niceness: 0,
            calm: None,
            memory: memory::Ceiling::default(),
            disk: disk::Slowed::default(),
        });
        self.changed = true;
        self.held.len() - 1
    }

    /// Sets one of its limits, after keeping what it was.
    fn set(&mut self, w: &mut dyn World, at: usize, file: &str, value: String) -> bool {
        let h = &mut self.held[at];
        if h.ours.get(file).is_some_and(|ours| ours.value == value) {
            return true;
        }
        if !h.before.contains_key(file) {
            let Some(before) = w.limit(&h.hold.path, file) else {
                return false;
            };
            h.before.insert(file.to_string(), before);
        }
        if !w.set(&h.hold.path, file, &value) {
            return false;
        }
        let ours = h.ours.entry(file.to_string()).or_default();
        if !ours.value.is_empty() {
            ours.earlier.push(std::mem::take(&mut ours.value));
            if ours.earlier.len() > 8 {
                ours.earlier.remove(0);
            }
        }
        (ours.value, ours.at) = (value, self.now);
        self.changed = true;
        true
    }

    /// The number the guard set, if it did.
    fn ours(&self, at: usize, file: &str) -> Option<u64> {
        number(&self.held[at].ours.get(file)?.value)
    }

    /// The unit's own limit, without the guard's; none when it has none.
    fn own(&self, w: &mut dyn World, at: usize, file: &str) -> Option<u64> {
        let h = &self.held[at];
        match h.before.get(file) {
            Some(before) => number(before),
            None => number(&w.limit(&h.hold.path, file)?),
        }
    }

    /// Puts one of its limits back as it was, unless somebody else changed it.
    fn restore(&mut self, w: &mut dyn World, at: usize, file: &str) {
        let h = &mut self.held[at];
        let (Some(ours), Some(before)) = (h.ours.remove(file), h.before.remove(file)) else {
            return;
        };
        let guards =
            |shown: String| shown == before || shown == ours.value || ours.earlier.contains(&shown);
        if w.limit(&h.hold.path, file).is_some_and(guards) {
            w.set(&h.hold.path, file, &before);
        }
        self.changed = true;
    }

    /// Undoes everything about a limit and forgets it.
    fn lift(&mut self, w: &mut dyn World, at: usize, why: What) {
        if self.held[at].hold.kind == Kind::Disk {
            self.open_disk(w, at);
        }
        let files: Vec<String> = self.held[at].ours.keys().cloned().collect();
        for file in files {
            self.restore(w, at, &file);
        }
        let held = self.held.remove(at);
        if matches!(held.stage, Stage::Paused { .. }) {
            for process in &held.family {
                w.send(*process, Signal::Continue);
            }
        }
        if held.niceness != 0 {
            // What it started since then took the niceness over.
            let all = w.processes(&held.hold.path, false);
            for process in family::with_children(&all, &held.family) {
                w.nice(process, -held.niceness);
            }
        }
        self.tell(&held, why);
    }

    /// systemd writes a unit's limits again when it reloads: ours return.
    fn keep(&mut self, w: &mut dyn World) {
        for h in &mut self.held {
            for (file, ours) in &mut h.ours {
                // It shows a moment after it was set.
                if self.now - ours.at < 3.0 {
                    continue;
                }
                let Some(shown) = w.limit(&h.hold.path, file) else {
                    continue;
                };
                if shown == ours.value {
                    continue;
                }
                if h.before.get(file) != Some(&shown) && !ours.earlier.contains(&shown) {
                    // Somebody chose another limit meanwhile: theirs returns
                    // later, and counts at once where it is lower.
                    let lower = number(&shown)
                        .zip(number(&ours.value))
                        .is_some_and(|(theirs, ours)| theirs < ours);
                    h.before.insert(file.clone(), shown);
                    if lower {
                        continue;
                    }
                }
                w.set(&h.hold.path, file, &ours.value);
                ours.at = self.now;
            }
        }
    }

    // --------------------------------------------------------- pausing

    /// Looks at some of a paused program's processes, at all of them when
    /// those are gone.
    fn look_at_family(&self, w: &mut dyn World, at: usize) -> Looks {
        let family = &self.held[at].family;
        let some = family.iter().step_by(family.len() / 50 + 1);
        let mut looks: Vec<_> = some.filter_map(|p| w.look(*p)).collect();
        if looks.is_empty() && family.len() > 50 {
            looks = family.iter().filter_map(|p| w.look(*p)).collect();
        }
        if looks.is_empty() {
            Looks::Gone
        } else if looks.iter().any(|look| look.asked_to_end) {
            Looks::AskedToEnd
        } else if looks.iter().all(|look| !look.stopped) {
            Looks::Running
        } else {
            Looks::Paused
        }
    }

    // --------------------------------------------------------- ending

    /// An administrator ends the program.
    fn end(&mut self, w: &mut dyn World, at: usize) {
        let h = &self.held[at];
        if h.hold.kind == Kind::Processes {
            self.end_crowd(w, at, What::Ended);
            return;
        }
        if h.family.is_empty() {
            let named = h.hold.culprit.as_ref().map_or(0, |culprit| culprit.pid);
            let weight = |p: &Process| match h.hold.kind {
                Kind::Processor => p.ticks,
                // The one they were told about.
                Kind::Disk => u64::from(p.id.pid == named),
                _ => p.memory,
            };
            let memory = h.hold.kind == Kind::Memory;
            match family::find(&w.processes(&h.hold.path, memory), weight) {
                Some(family) if family.apart => self.held[at].family = family.members,
                // The unit's own program: whoever runs the unit restarts it.
                _ => return,
            }
        }
        for process in self.held[at].family.clone() {
            w.send(process, Signal::End);
            w.send(process, Signal::Continue);
        }
        self.ending(at, true);
    }

    fn ending(&mut self, at: usize, ordered: bool) {
        let by = self.now + TO_END;
        self.held[at].stage = Stage::Ending { by, ordered };
        self.held[at].hold.ending = true;
        self.changed = true;
    }

    /// Answers whether the program is gone.
    fn watch_ending(&mut self, w: &mut dyn World, at: usize) -> bool {
        let Stage::Ending { by, ordered } = self.held[at].stage else {
            return false;
        };
        let alive: Vec<Pid> = self.held[at]
            .family
            .iter()
            .copied()
            .filter(|p| w.look(*p).is_some())
            .collect();
        if alive.is_empty() {
            let held = self.held[at].clone();
            self.tell(&held, if ordered { What::Ended } else { What::Gone });
            return true;
        }
        if self.now >= by {
            if ordered {
                for process in alive {
                    w.send(process, Signal::Kill);
                }
                self.held[at].stage = Stage::Ending {
                    by: self.now + 2.0,
                    ordered,
                };
            } else {
                // It did not follow the request: its limit still holds it.
                self.go_on(at);
            }
        }
        false
    }

    /// The program runs again, under its limit.
    fn go_on(&mut self, at: usize) {
        let h = &mut self.held[at];
        h.stage = Stage::Held { since: self.now };
        if h.hold.way == Way::Paused {
            h.hold.way = Way::Ceiling;
        }
        h.hold.ending = false;
        h.family.clear();
        h.calm = None;
        h.memory.go_on(self.now);
        self.changed = true;
    }
}

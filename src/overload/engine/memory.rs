//! Memory: a ceiling for what grows, before it needs one, and a pause for
//! the one program that does not stop.

use serde::{Deserialize, Serialize};

use super::{
    super::world::{AtLimit, Resource},
    *,
};

/// A program that took this much more memory lately, in percent of all, is
/// one that could use it up.
const GROWN: u64 = 8;
/// Memory is getting short below this much available, in percent of all, and
/// is not above that.
const SHORT: u64 = 40;
const PLENTY: u64 = 45;
/// With less room than this, in percent of all, a program that grows may take
/// only a part of it between two looks: that gives the others' waiting time
/// to show before the last of it is gone.
const SLOWER: u64 = 10;
/// Waiting for memory (all at once, ten seconds, percent) that is trouble …
const WAIT: f64 = 10.0;
/// … and that is when one program took this much of the memory lately.
const WAIT_ONE: f64 = 4.0;
const MUCH: u64 = 25;
/// Others waiting for memory while a program is already held, and no longer.
const OTHERS_WAIT: f64 = 10.0;
const OTHERS_FINE: f64 = 3.0;
/// A step against waiting gets this long to show.
const STEP: f64 = 8.0;
/// A program may move this long to the swap what it cannot keep, before it
/// is paused; and push this long against a ceiling that still rises.
const PUSHING: f64 = 10.0;
/// So long when others run in its unit: they wait at the same ceiling.
const PUSHING_BESIDE: f64 = 3.0;
/// The first pause lasts at least this long, each one after it twice as long.
const PAUSE: f64 = 10.0;
const PAUSE_MOST: f64 = 30.0 * 60.0;
/// Where the server got into trouble once, it is kept away from this long.
const REMEMBERED: f64 = 2.0 * 3600.0;
/// Told at most this often that memory is short without a culprit.
const CROWDED_EVERY: f64 = 3600.0;
/// A program that pushes gets this much past its ceiling, in percent of all,
/// before the kernel has slowed it down.
const OVERSHOOT: u64 = 3;
/// The files programs run from count at most this much (percent of all).
const MAPPED_MOST: u64 = 15;

#[derive(Debug, Default)]
pub(super) struct Watch {
    /// Programs wait for memory since then.
    trouble: Option<f64>,
    /// When that was, and how much was available.
    learned: Option<(f64, u64)>,
    /// The last step against it.
    stepped: Option<f64>,
    /// How long the programs wait that no ceiling holds, and since when that
    /// is too long.
    others: Stall,
    suffering: Option<f64>,
    crowded: Option<f64>,
}

/// A ceiling on memory (`memory.high`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Ceiling {
    /// What the server had left for it at the last look.
    room: u64,
    /// Others waited although there was room: the ceiling stays where it is
    /// until they are fine and there is more.
    pressed: bool,
    roomy: Option<f64>,
    /// How often the program wanted more so far, since when it does again and
    /// again, and when it last did.
    pushes: Option<u64>,
    pub(super) pushing: Option<f64>,
    pushed: f64,
    /// How often the kernel ended something of it.
    killed: u64,
    /// Pauses so far, for the length of the next.
    pauses: u32,
    /// When the unit's processes are looked through again.
    search: f64,
    /// The unit is the program itself: there is nobody beside it to spare.
    alone: bool,
    /// A database runs in the unit: it may have nearly all there is.
    database: bool,
}

impl Ceiling {
    /// There is some left, and nobody waits: the ceiling still rises.
    fn rises(&self, total: u64) -> bool {
        !self.pressed && self.room >= total / 100
    }

    /// Notes what the kernel counted. Answers whether it ended something.
    fn count(&mut self, counted: AtLimit, now: f64) -> bool {
        let killed = self.pushes.is_some() && counted.killed > self.killed;
        if self.pushes.is_some_and(|before| counted.pushed > before) {
            self.pushing.get_or_insert(now);
            self.pushed = now;
        } else if now - self.pushed > 4.0 {
            // The kernel lets a program over its ceiling sleep two seconds at
            // a time.
            self.pushing = None;
        }
        self.pushes = Some(counted.pushed);
        self.killed = counted.killed;
        killed
    }

    /// The program runs again after a pause.
    pub(super) fn go_on(&mut self, now: f64) {
        self.pressed = false;
        self.roomy = None;
        self.pushing = None;
        self.search = now + 3.0;
    }
}

/// What always stays available: enough for the others' own small needs.
pub(super) fn least(total: u64) -> u64 {
    percent(total, 3).clamp((160 * MIB).min(percent(total, 8)), 2048 * MIB)
}

/// The unit has all that its own limits allow.
fn at_its_own_limit(w: &mut dyn World, track: &Track) -> bool {
    ["memory.max", "memory.high"].iter().any(|file| {
        w.limit(&track.path, file)
            .and_then(|limit| number(&limit))
            .is_some_and(|limit| track.counted >= percent(limit, 95))
    })
}

impl Engine {
    /// What stays available for the others: a little always, the files they
    /// run from, and more where the server got into trouble with more left.
    pub(super) fn floor(&self, host: &Host) -> u64 {
        let held: HashSet<u64> = self.holding(Kind::Memory).into_iter().collect();
        let mapped: f64 = self
            .tracks
            .iter()
            .filter(|(id, _)| !held.contains(id))
            .map(|(_, track)| track.mapped)
            .sum();
        let least = least(host.total) + (mapped as u64).min(percent(host.total, MAPPED_MOST));
        match self.memory.learned {
            Some((at, left)) if self.now - at < REMEMBERED => {
                (left + percent(host.total, 3)).clamp(least, percent(host.total, 20).max(least))
            }
            _ => least,
        }
    }

    /// Memory is getting short, or something already waits for it.
    pub(super) fn tight(&self, host: &Host) -> bool {
        host.available < percent(host.total, SHORT)
            || host.memory.full >= WAIT_ONE
            || self.held.iter().any(|h| h.hold.kind == Kind::Memory)
    }

    pub(super) fn watch_memory(&mut self, w: &mut dyn World, host: &Host, tight: bool) {
        let mut killed = Vec::new();
        for h in &mut self.held {
            if h.hold.kind == Kind::Memory {
                let counted = w.at_limit(&h.hold.path).unwrap_or_default();
                if h.memory.count(counted, self.now) {
                    killed.push(h.clone());
                }
            }
        }
        for held in killed {
            self.tell(&held, What::Killed);
        }

        self.memory.others = self.others(w, host);
        if self.memory.others.some >= OTHERS_WAIT {
            self.memory.suffering.get_or_insert(self.now);
        } else {
            self.memory.suffering = None;
        }
        self.waiting(w, host);
        if tight {
            self.ceilings(w, host);
        }
        for cgroup in self.holding(Kind::Memory) {
            if let Some(at) = self.position(cgroup, Kind::Memory) {
                self.watch_ceiling(w, at, host);
            }
        }
    }

    /// How long the programs wait for memory that no limit holds. One that is
    /// held waits all the time, and so does a container at the limit its
    /// owner gave it: that is the limit at work, and no lack of memory.
    fn others(&self, w: &mut dyn World, host: &Host) -> Stall {
        if host.memory.some < 1.0 {
            return host.memory;
        }
        let held: HashSet<u64> = self
            .held
            .iter()
            .filter(|h| h.hold.kind == Kind::Memory)
            .filter(|h| h.stage != Stage::Ready || h.memory.pushing.is_some())
            .map(|h| h.cgroup)
            .collect();
        let mut most = Stall::default();
        for (_, track) in self.tracks.iter().filter(|(id, _)| !held.contains(id)) {
            let Some(stall) = w.stall(&track.path, Resource::Memory) else {
                continue;
            };
            if stall.some > most.some.max(1.0) && !at_its_own_limit(w, track) {
                most.some = stall.some;
                most.full = most.full.max(stall.full);
            }
        }
        most
    }

    /// The programs that took at least `share` percent of the memory lately
    /// and may be limited, the greediest first.
    fn growing(&self, host: &Host, share: u64) -> Vec<(u64, u64)> {
        let mut growing = self.grew(host, share);
        growing.retain(|(_, id)| !self.let_go(&self.tracks[id].path));
        growing
    }

    /// The same with the ones an administrator let go on.
    fn grew(&self, host: &Host, share: u64) -> Vec<(u64, u64)> {
        let least = percent(host.total, share);
        let mut growing: Vec<(u64, u64)> = self
            .tracks
            .iter()
            .map(|(id, track)| (track.grown(self.now), *id))
            .filter(|(grown, id)| *grown >= least && !self.exempt(&self.tracks[id].path))
            .collect();
        growing.sort_unstable_by(|a, b| b.cmp(a));
        growing
    }

    // ------------------------------------------------- before it is short

    /// Every program that grows a lot gets a ceiling before it needs one: all
    /// it has, and what is left without the others' part. The kernel holds it
    /// there however fast it is.
    fn ceilings(&mut self, w: &mut dyn World, host: &Host) {
        if host.available < percent(host.total, SHORT) {
            let spared = self.spared();
            for (grown, cgroup) in self.grew(host, GROWN).into_iter().take(4) {
                if grown < spared / 2 || self.position(cgroup, Kind::Memory).is_some() {
                    continue;
                }
                let path = self.tracks[&cgroup].path.clone();
                let processes = w.processes(&path, false);
                let at = self.hold(cgroup, &path, Kind::Memory, Way::Ceiling);
                self.held[at].memory.database = processes.iter().any(|p| exempt::database(&p.name));
            }
        }
        let floor = self.floor(host);
        let last = least(host.total) + percent(host.total, OVERSHOOT);
        for at in 0..self.held.len() {
            if self.held[at].hold.kind != Kind::Memory {
                continue;
            }
            // One that was let go on may take nearly all of it, and so may
            // what other programs wait for.
            let let_go = self.let_go(&self.held[at].hold.path);
            let h = &mut self.held[at];
            let floor = if let_go || h.memory.database {
                last
            } else {
                floor
            };
            let over = if h.memory.pushing.is_some() {
                percent(host.total, OVERSHOOT)
            } else {
                0
            };
            let room = host.available.saturating_sub(floor + over);
            let step = if room < percent(host.total, SLOWER) {
                room / 4
            } else {
                room
            };
            h.memory.room = room;
            if !matches!(h.stage, Stage::Ready | Stage::Held { .. }) {
                continue;
            }
            let Some(needs) = self.tracks.get(&h.cgroup).map(|track| track.needs) else {
                continue;
            };
            if room > 0 && !h.memory.pressed {
                self.ceiling(w, at, host, needs + step);
            } else if self.ours(at, "memory.high").is_none() {
                self.ceiling(w, at, host, needs);
            } else {
                self.give_back(w, at, host, needs);
            }
        }
    }

    /// The others need memory a held program has: what fits into its part of
    /// the swap goes there. Its ceiling comes down with it, and never rises.
    fn give_back(&mut self, w: &mut dyn World, at: usize, host: &Host, needs: u64) {
        let short = self.floor(host).saturating_sub(host.available);
        let back = short.min(self.swap_left(at));
        let ceiling = self.ours(at, "memory.high").unwrap_or(u64::MAX);
        if back >= 16 * MIB && needs - back < ceiling {
            self.ceiling(w, at, host, needs - back);
        }
    }

    /// Sets a unit's ceiling to `bytes`; one of its own that is lower stays.
    fn ceiling(&mut self, w: &mut dyn World, at: usize, host: &Host, bytes: u64) {
        let bytes = bytes.max(16 * MIB).div_ceil(MIB) * MIB;
        // Small steps are not worth the kernel's work.
        let step = (host.total / 400).max(4 * MIB);
        if self
            .ours(at, "memory.high")
            .is_some_and(|ours| ours.abs_diff(bytes) < step)
        {
            return;
        }
        // It may move half of what the swap has left there, and no more.
        if !self.held[at].ours.contains_key("memory.swap.max") {
            let most = (self.swapped(at) + host.swap_free / 2) / MIB * MIB;
            if self
                .own(w, at, "memory.swap.max")
                .is_none_or(|own| own > most)
            {
                self.set(w, at, "memory.swap.max", most.to_string());
            }
        }
        if self.own(w, at, "memory.high").is_none_or(|own| own > bytes) {
            self.set(w, at, "memory.high", bytes.to_string());
        }
        self.held[at].hold.limit = self.ours(at, "memory.high").unwrap_or(0);
    }

    fn swapped(&self, at: usize) -> u64 {
        self.tracks
            .get(&self.held[at].cgroup)
            .map_or(0, |track| track.swapped)
    }

    /// What a held program may still move to the swap.
    fn swap_left(&self, at: usize) -> u64 {
        self.ours(at, "memory.swap.max")
            .map_or(0, |most| most.saturating_sub(self.swapped(at)))
    }

    // --------------------------------------------------- when others wait

    /// Programs wait for memory although some seems to be left: whoever took
    /// most gets no more.
    fn waiting(&mut self, w: &mut dyn World, host: &Host) {
        let full = self.memory.others.full;
        let one = full >= WAIT_ONE && !self.growing(host, MUCH).is_empty();
        let trouble = (one || full >= WAIT) && host.available < percent(host.total, 25);
        if !trouble {
            self.memory.trouble = None;
            return;
        }
        let since = *self.memory.trouble.get_or_insert(self.now);
        let stepped = self.memory.stepped;
        if self.now - since < 1.0 || stepped.is_some_and(|at| self.now - at < STEP) {
            return;
        }
        self.memory.stepped = Some(self.now);
        // Later ceilings keep clear of this.
        if self
            .memory
            .learned
            .is_none_or(|(at, left)| self.now - at >= REMEMBERED || left < host.available)
        {
            self.memory.learned = Some((self.now, host.available));
        }
        if let Some(cgroup) = self.next(host) {
            let (path, needs) = {
                let track = &self.tracks[&cgroup];
                (track.path.clone(), track.needs)
            };

            let at = self.hold(cgroup, &path, Kind::Memory, Way::Ceiling);
            self.held[at].memory.pressed = true;
            self.ceiling(w, at, host, needs);
            if self.held[at].stage == Stage::Ready {
                self.held[at].stage = Stage::Held { since: self.now };
            }
            self.held[at].hold.used = self.tracks[&cgroup].has();
            self.begin(at, host);
        } else if !self.busy()
            && self
                .memory
                .crowded
                .is_none_or(|at| self.now - at >= CROWDED_EVERY)
        {
            self.memory.crowded = Some(self.now);
            let mut biggest: Vec<(String, u64)> = self
                .tracks
                .values()
                .map(|track| (track.path.clone(), track.has()))
                .collect();
            biggest.sort_by_key(|(_, has)| std::cmp::Reverse(*has));
            biggest.truncate(3);
            self.event(Event {
                biggest,
                total: host.total,
                left: host.available,
                ..Event::new(What::Crowded)
            });
        }
    }

    /// Some program is at its ceiling already.
    fn busy(&self) -> bool {
        self.held
            .iter()
            .any(|h| h.hold.kind == Kind::Memory && h.stage != Stage::Ready)
    }

    /// The program to hold next: the one that grew most of those not held
    /// yet. While the guard is too new to know who grew, the biggest.
    fn next(&self, host: &Host) -> Option<u64> {
        let free = |id: &u64| {
            self.position(*id, Kind::Memory).is_none_or(|at| {
                let h = &self.held[at];
                !h.memory.pressed && matches!(h.stage, Stage::Ready | Stage::Held { .. })
            })
        };
        let first = |grew: Vec<(u64, u64)>| grew.into_iter().find(|(_, id)| free(id));
        if let Some((grown, id)) = first(self.growing(host, 3)) {
            return (grown >= self.spared() / 2).then_some(id);
        }
        if self.busy() {
            return None;
        }
        // The server stands still: one that was let go on has to wait again.
        if let Some((_, id)) = first(self.grew(host, 3)) {
            return Some(id);
        }
        if self.first.is_some_and(|at| self.now - at >= LATELY) {
            return None;
        }
        self.tracks
            .iter()
            .filter(|(id, track)| {
                track.has() >= percent(host.total, 30) && !self.exempt(&track.path) && free(id)
            })
            .max_by_key(|(_, track)| track.has())
            .map(|(id, _)| *id)
    }

    /// What the greediest took of those that are always left alone or never
    /// limited. Others that took far less are not to blame.
    fn spared(&self) -> u64 {
        self.tracks
            .values()
            .filter(|track| self.exempt(&track.path))
            .map(|track| track.grown(self.now))
            .max()
            .unwrap_or(0)
    }

    // --------------------------------------------------- at its ceiling

    fn watch_ceiling(&mut self, w: &mut dyn World, at: usize, host: &Host) {
        let (needs, swapped, grown) = match self.tracks.get(&self.held[at].cgroup) {
            Some(track) => (track.needs, track.swapped, track.grown(self.now)),
            None => (0, 0, 0),
        };
        self.uses(at, needs + swapped, host.total / 100);
        match self.held[at].stage {
            Stage::Ready if self.at_ceiling(w, at, host, needs) => {
                self.held[at].stage = Stage::Held { since: self.now };
                self.held[at].hold.used = needs + swapped;
                self.pause_if_needed(w, at, host);
                self.begin(at, host);
            }
            Stage::Ready => {
                let plenty = host.available >= percent(host.total, PLENTY);
                if plenty || grown < percent(host.total, GROWN / 2) {
                    self.lift(w, at, What::Eased);
                }
            }
            Stage::Held { since } => self.watch_held(w, at, host, since, needs),
            Stage::Paused { until, .. } => self.watch_paused(w, at, host, until, needs, swapped),
            Stage::Ending { .. } => {
                if self.watch_ending(w, at) {
                    self.quiet(at);
                }
            }
        }
    }

    /// The program is at its ceiling and wants more.
    fn at_ceiling(&self, w: &mut dyn World, at: usize, host: &Host, needs: u64) -> bool {
        let h = &self.held[at];
        let Some(since) = h.memory.pushing else {
            return false;
        };
        if h.memory.rises(host.total) && self.now - since < PUSHING {
            return false;
        }
        // Cached files fill a ceiling too, and are dropped again for nothing.
        let ceiling = self.ours(at, "memory.high").unwrap_or(0);
        needs >= percent(ceiling, 90)
            || w.stall(&h.hold.path, Resource::Memory)
                .is_some_and(|stall| stall.full >= 20.0)
    }

    fn watch_held(&mut self, w: &mut dyn World, at: usize, host: &Host, since: f64, needs: u64) {
        let fine = self.memory.others.some < OTHERS_FINE;
        let h = &mut self.held[at];
        let roomy = h.memory.room >= percent(host.total, 5);
        if h.memory.pressed && fine && roomy {
            // There is more again: the ceiling rises from now on.
            let since = *h.memory.roomy.get_or_insert(self.now);
            h.memory.pressed = self.now - since < PAUSE;
        } else {
            h.memory.roomy = None;
        }
        if h.memory.pushing.is_some() {
            h.calm = None;
            self.pause_if_needed(w, at, host);
            if self.held[at].memory.alone && self.now - since >= 10.0 {
                self.stop_at(w, at, host, needs);
            }
            return;
        }
        let calm = *h.calm.get_or_insert(self.now);
        if fine && self.now - calm >= if roomy { 30.0 } else { 60.0 } {
            // Nothing holds it any more. Its ceiling stays, for the next time.
            let held = h.clone();
            self.tell(&held, What::Eased);
            self.quiet(at);
        }
    }

    /// A program at its ceiling slows everybody in its unit. The one program
    /// is paused when it could not go on anyway (nothing left to move to the
    /// swap), when others still wait, or after a while; a unit that is the
    /// program itself is left to its ceiling.
    fn pause_if_needed(&mut self, w: &mut dyn World, at: usize, host: &Host) {
        let h = &self.held[at];
        let pushing = self.now - h.memory.pushing.unwrap_or(self.now);
        let suffering = self
            .memory
            .suffering
            .is_some_and(|since| self.now - since >= 1.0);
        let (rises, swaps) = (h.memory.rises(host.total), self.swap_left(at) >= 16 * MIB);
        let due = |apart: bool| {
            let stuck = !rises && (!swaps || (apart && pushing >= PUSHING_BESIDE));
            suffering || stuck || pushing >= PUSHING
        };
        // Who it is, is asked at once: the message names it.
        let known = h.memory.search > 0.0;
        if (known && !due(h.hold.apart)) || self.now < h.memory.search {
            return;
        }
        let processes = w.processes(&h.hold.path, true);
        // Hundreds of them take a moment to look through.
        self.held[at].memory.search = self.now + 1.0 + processes.len() as f64 / 50.0;
        let family = family::find(&processes, |p| p.memory);
        // Files in memory (`/dev/shm`) belong to no process: then nobody is
        // to blame.
        let needs = self
            .tracks
            .get(&self.held[at].cgroup)
            .map_or(0, |track| track.has());
        let family = family.filter(|family| {
            let members: HashSet<Pid> = family.members.iter().copied().collect();
            let its = processes.iter().filter(|p| members.contains(&p.id));
            its.map(|p| p.memory).sum::<u64>() >= needs / 2
        });
        self.blame(at, family.as_ref());
        self.held[at].memory.alone = false;
        let Some(family) = family else { return };
        let is = |test: fn(&str) -> bool| {
            let mut its = processes.iter().filter(|p| test(&p.name));
            its.any(|p| family.members.contains(&p.id))
        };
        if !family.apart {
            // The kernel may end it a little above its ceiling, unless that
            // costs data.
            self.held[at].memory.alone = !is(exempt::keeps_data);
        } else if due(true) && !is(exempt::database) {
            self.pause(w, at, host, &family);
        }
    }

    fn pause(&mut self, w: &mut dyn World, at: usize, host: &Host, family: &Family) {
        for process in &family.members {
            w.send(*process, Signal::Stop);
        }
        // And what it started meanwhile.
        let all = w.processes(&self.held[at].hold.path, false);
        let members = family::with_children(&all, &family.members);
        for process in members.iter().filter(|p| !family.members.contains(p)) {
            w.send(*process, Signal::Stop);
        }
        let h = &mut self.held[at];
        h.family = members;
        let doubled = f64::from(2u32.saturating_pow(h.memory.pauses.min(12)));
        h.memory.pauses += 1;
        h.stage = Stage::Paused {
            since: self.now,
            until: self.now + (PAUSE * doubled).min(PAUSE_MOST),
        };
        h.hold.way = Way::Paused;
        h.calm = None;
        self.changed = true;
        let needs = self
            .tracks
            .get(&self.held[at].cgroup)
            .map_or(0, |track| track.needs);
        self.spare(w, at, host, needs);
    }

    /// Room for the neighbours of a paused program: they did nothing. Not
    /// more than the server has.
    fn spare(&mut self, w: &mut dyn World, at: usize, host: &Host, needs: u64) {
        let half = least(host.total) / 2;
        let room = host.available.saturating_sub(half).min(half);
        if room > 0 {
            self.ceiling(w, at, host, needs + room);
        } else {
            self.give_back(w, at, host, needs);
        }
    }

    /// The paused program goes on once the memory is there, or once somebody
    /// lets it, and may end when it was asked to.
    fn watch_paused(
        &mut self,
        w: &mut dyn World,
        at: usize,
        host: &Host,
        until: f64,
        needs: u64,
        swapped: u64,
    ) {
        let left = host.available.saturating_sub(swapped);
        let fits = left >= self.floor(host) + percent(host.total, 5);
        let over = self.now >= until && fits && self.memory.others.some < OTHERS_FINE;
        let looks = self.look_at_family(w, at);
        if over || matches!(looks, Looks::AskedToEnd) {
            for process in &self.held[at].family {
                w.send(*process, Signal::Continue);
            }
        }
        match looks {
            Looks::Gone => {
                let held = self.held[at].clone();
                self.tell(&held, What::Gone);
                self.quiet(at);
            }
            Looks::AskedToEnd => self.ending(at, false),
            Looks::Running => self.go_on(at),
            Looks::Paused if over => self.go_on(at),
            Looks::Paused => self.spare(w, at, host, needs),
        }
    }

    /// Nothing left to tell about this one; its ceiling stays until memory is
    /// no longer short.
    fn quiet(&mut self, at: usize) {
        let h = &mut self.held[at];
        h.stage = Stage::Ready;
        h.shown = false;
        h.hold.way = Way::Ceiling;
        h.hold.culprit = None;
        h.hold.apart = false;
        h.hold.ending = false;
        h.family.clear();
        h.calm = None;
        h.memory = Ceiling {
            pushes: h.memory.pushes,
            killed: h.memory.killed,
            pauses: h.memory.pauses,
            room: h.memory.room,
            ..Ceiling::default()
        };
        self.changed = true;
    }

    /// A unit that is the program itself and does not stop is ended by the
    /// kernel a little above its ceiling, alone; what starts it again starts
    /// it again.
    fn stop_at(&mut self, w: &mut dyn World, at: usize, host: &Host, needs: u64) {
        let Some(ceiling) = self.ours(at, "memory.high") else {
            return;
        };
        let margin = least(host.total) / 2;
        let most = (ceiling + margin).max(needs + margin / 2) / MIB * MIB;
        let close = |ours: u64| ours.abs_diff(most) < 16 * MIB;
        if self.ours(at, "memory.max").is_some_and(close)
            || self.own(w, at, "memory.max").is_some_and(|own| own <= most)
        {
            return;
        }
        self.set(w, at, "memory.max", most.to_string());
    }
}

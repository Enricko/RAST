//! Processor: a program that keeps every core busy lets the others in its unit
//! go first. Between units the kernel is fair by itself. It loses nothing
//! while they have nothing to do, so nobody is told.

use super::*;

/// The cores are all busy, and are no longer (shares).
const BUSY: f64 = 0.92;
const NOT_BUSY: f64 = 0.75;
/// For this long.
const BUSY_FOR: f64 = 8.0;
/// Two looks at the programs' time are this far apart.
const LOOK: f64 = 4.0;
/// The one uses this share of all cores.
const MOST: f64 = 0.4;
/// Niceness for the one inside a unit.
const NICER: i32 = 10;

#[derive(Debug, Default)]
pub(super) struct Watch {
    busy: Series,
    since: Option<f64>,
    look: Option<(f64, HashMap<u64, u64>)>,
    /// The program picked, and its processes' time then.
    pick: Option<(f64, u64, Vec<Process>)>,
}

impl Watch {
    pub(super) fn watching(&self) -> bool {
        self.since.is_some()
    }
}

impl Engine {
    pub(super) fn watch_processor(&mut self, w: &mut dyn World, host: &Host) {
        self.processor.busy.push(self.now, host.busy_us);
        let cores = f64::from(host.cpus.max(1));
        let Some(busy) = self
            .processor
            .busy
            .per_second(2.0)
            .map(|us| us / 1e6 / cores)
        else {
            return;
        };
        for cgroup in self.holding(Kind::Processor) {
            let Some(at) = self.position(cgroup, Kind::Processor) else {
                continue;
            };
            if self.watch_ending(w, at) {
                self.lift(w, at, What::Ended);
            } else if busy >= NOT_BUSY {
                self.held[at].calm = None;
            } else if self.now - *self.held[at].calm.get_or_insert(self.now) >= 20.0 {
                self.lift(w, at, What::Eased);
            }
        }
        if busy < BUSY || !self.holding(Kind::Processor).is_empty() {
            self.processor.since = None;
            self.processor.look = None;
            self.processor.pick = None;
            return;
        }
        let since = *self.processor.since.get_or_insert(self.now);
        if self.now - since < BUSY_FOR {
            return;
        }
        match self.processor.pick.take() {
            Some((then, cgroup, before)) if self.now - then >= 1.0 => {
                self.give_way(w, host, cgroup, &before, self.now - then);
            }
            Some(pick) => self.processor.pick = Some(pick),
            None => self.pick_busiest(w, cores),
        }
    }

    /// Picks the program that uses most of the cores, if one does.
    fn pick_busiest(&mut self, w: &mut dyn World, cores: f64) {
        let last = self.processor.look.as_ref();
        if last.is_some_and(|(at, _)| self.now - at < LOOK) {
            return;
        }
        let mut look = HashMap::new();
        let mut most: Option<(u64, u64, String)> = None;
        for program in w.programs() {
            let Some(us) = w.busy_us(&program.path) else {
                continue;
            };
            look.insert(program.id, us);
            let before = last.and_then(|(_, look)| look.get(&program.id));
            let used = before.map_or(0, |before| us.saturating_sub(*before));
            if most.as_ref().is_none_or(|(other, _, _)| used > *other)
                && !self.spares(&program.path)
            {
                most = Some((used, program.id, program.path));
            }
        }
        let seconds = last.map(|(at, _)| self.now - at);
        self.processor.look = Some((self.now, look));
        let (Some(seconds), Some((us, cgroup, path))) = (seconds, most) else {
            return;
        };
        if us as f64 / 1e6 / seconds / cores >= MOST {
            self.processor.pick = Some((self.now, cgroup, w.processes(&path, false)));
        }
    }

    fn give_way(
        &mut self,
        w: &mut dyn World,
        host: &Host,
        cgroup: u64,
        before: &[Process],
        seconds: f64,
    ) {
        let Some(path) = w
            .programs()
            .into_iter()
            .find(|p| p.id == cgroup)
            .map(|p| p.path)
        else {
            return;
        };
        let earlier: HashMap<Pid, u64> = before.iter().map(|p| (p.id, p.ticks)).collect();
        let mut now = w.processes(&path, false);
        for process in &mut now {
            let before = earlier.get(&process.id).copied().unwrap_or(0);
            process.ticks = process.ticks.saturating_sub(before);
        }
        let used: u64 = now.iter().map(|p| p.ticks).sum();
        let family = family::find(&now, |p| p.ticks).filter(|family| family.apart);
        let Some(family) = family else {
            // The unit is the program: it already has no more than its share.
            self.processor.since = Some(self.now + 60.0);
            return;
        };
        let at = self.hold(cgroup, &path, Kind::Processor, Way::Yields);
        self.blame(at, Some(&family));
        for process in &family.members {
            w.nice(*process, NICER);
        }
        let h = &mut self.held[at];
        h.stage = Stage::Held { since: self.now };
        // Ticks are hundredths of a second.
        let all = u64::from(host.cpus.max(1)) * 100;
        h.hold.used = (used as f64 / seconds / all as f64 * 10_000.0).min(10_000.0) as u64;
        h.niceness = NICER;
        h.family = family.members;
        self.begin(at, host);
    }
}

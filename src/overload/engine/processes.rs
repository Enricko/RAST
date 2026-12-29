//! Processes: a unit in which processes start each other without an end may
//! start no more, before the server runs out of memory or of numbers for
//! them. The ones that do nothing else stand still, and leave their
//! neighbours some room. Two terminals with the same shell are neighbours:
//! what belongs together is told by its session.

use super::*;

/// From this many processes and threads on, and this many more in a second,
/// it is worth a look at who starts them.
const MANY: u64 = 3000;
const MORE: f64 = 200.0;
/// So many of the same name, all of them young, are a crowd. A service with
/// many threads, or one that has had many processes for long, is none.
const CROWD: u64 = 2000;
const YOUNG: f64 = 60.0;
/// The neighbours of a crowd can still start this many.
const SPARE: u64 = 256;
/// Ticks of a process's start in a second, on every Linux.
const TICKS: f64 = 100.0;

#[derive(Debug, Default)]
pub(super) struct Watch {
    all: Series,
}

impl Engine {
    /// The server has half of all the processes it can have, or starts very
    /// many.
    pub(super) fn crowd(&mut self, host: &Host) -> bool {
        let all = &mut self.processes.all;
        all.push(self.now, host.tasks);
        nearly_full(host)
            || (host.tasks >= MANY.min(host.tasks_max / 5)
                && all.per_second(1.0).is_some_and(|more| more >= MORE))
    }

    pub(super) fn watch_processes(&mut self, w: &mut dyn World, host: &Host, crowd: bool) {
        for cgroup in self.holding(Kind::Processes) {
            if let Some(at) = self.position(cgroup, Kind::Processes) {
                self.watch_crowd(w, at);
            }
        }
        if !crowd {
            return;
        }
        let most = self
            .tracks
            .iter()
            .filter_map(|(id, track)| Some((w.tasks(&track.path)?, *id)))
            .max();
        let Some((tasks, cgroup)) = most else { return };
        let path = self.tracks[&cgroup].path.clone();
        if self.exempt(&path)
            || (self.let_go(&path) && !nearly_full(host))
            || tasks * 2 < host.tasks
            || self.position(cgroup, Kind::Processes).is_some()
        {
            return;
        }
        let all = w.processes(&path, false);
        let crowd = self.young(&all, CROWD.min(host.tasks_max / 10));
        if crowd.is_none() && !nearly_full(host) {
            return;
        }
        let at = self.hold(cgroup, &path, Kind::Processes, Way::Counted);
        if !self.set(w, at, "pids.max", tasks.to_string()) {
            self.held.remove(at);
            return;
        }
        let h = &mut self.held[at];
        h.stage = Stage::Held { since: self.now };
        (h.hold.used, h.hold.limit) = (tasks, tasks);
        if let Some(crowd) = crowd {
            self.stop_crowd(w, at, &crowd.name);
        }
        self.begin(at, host);
    }

    /// The crowd: at least `many` young processes of one name, and most of
    /// all there are.
    fn young(&self, all: &[Process], many: u64) -> Option<Crowd> {
        let mut names: HashMap<&str, Vec<&Process>> = HashMap::new();
        for process in all {
            // A shell of the same name was there long before.
            if process.id.started as f64 / TICKS + YOUNG > self.now {
                names.entry(&process.name).or_default().push(process);
            }
        }
        let (name, mut young) = names.into_iter().max_by_key(|(_, all)| all.len())?;
        if (young.len() as u64) < many || young.len() * 2 < all.len() {
            return None;
        }
        // The terminal beside it has a shell of the same name, too.
        if let Some(session) = most(young.iter().map(|p| p.session), young.len() * 9 / 10) {
            young.retain(|p| p.session == session);
        }
        // A person's shell is one of them only when it is the one that starts
        // them.
        let parent = most(young.iter().map(|p| p.parent), young.len() / 2);
        young.retain(|p| !(p.terminal && p.session == p.id.pid));
        let mut members: Vec<Pid> = young.iter().map(|p| p.id).collect();
        let starts = all.iter().find(|p| Some(p.id.pid) == parent);
        if let Some(starts) = starts.filter(|p| !members.contains(&p.id)) {
            members.insert(0, starts.id);
        }
        Some(Crowd {
            name: name.to_string(),
            members,
        })
    }

    /// Pauses all of them at once, while the unit stands still for a moment.
    fn stop_crowd(&mut self, w: &mut dyn World, at: usize, name: &str) {
        let path = self.held[at].hold.path.clone();
        let frozen = w.freeze(&path, true);
        let all = w.processes(&path, false);
        let crowd = self.young(&all, 1).filter(|crowd| crowd.name == name);
        let members = crowd.map_or(Vec::new(), |crowd| crowd.members);
        let apart = family::goes_on_without(&all, &members);
        for process in members.iter().filter(|_| apart) {
            w.send(*process, Signal::Stop);
        }
        if frozen {
            w.freeze(&path, false);
        }
        let tasks = w.tasks(&path).unwrap_or(self.held[at].hold.limit);
        let h = &mut self.held[at];
        h.hold.culprit = Some(Culprit {
            name: name.to_string(),
            pid: members.first().map_or(0, |p| p.pid),
            processes: u32::try_from(members.len()).unwrap_or(u32::MAX),
        });
        if !apart {
            return;
        }
        h.family = members;
        h.hold.way = Way::Paused;
        h.hold.apart = true;
        h.hold.limit = tasks + SPARE;
        // It does not get better by itself.
        h.stage = Stage::Paused {
            since: self.now,
            until: f64::MAX,
        };
        self.set(w, at, "pids.max", (tasks + SPARE).to_string());
    }

    fn watch_crowd(&mut self, w: &mut dyn World, at: usize) {
        let tasks = w.tasks(&self.held[at].hold.path).unwrap_or(0);
        let limit = self.held[at].hold.limit;
        self.uses(at, tasks, limit / 50);
        let stage = self.held[at].stage;
        if matches!(stage, Stage::Paused { .. }) {
            match self.look_at_family(w, at) {
                Looks::Gone => self.lift(w, at, What::Gone),
                Looks::AskedToEnd => self.end_crowd(w, at, What::Gone),
                Looks::Running => self.go_on(at),
                Looks::Paused => {}
            }
        } else if tasks * 10 >= limit * 7 {
            self.held[at].calm = None;
        } else if self.now - *self.held[at].calm.get_or_insert(self.now) >= 20.0 {
            self.lift(w, at, What::Eased);
        }
    }

    /// They start each other: only all of them at once helps, while the unit
    /// stands still.
    pub(super) fn end_crowd(&mut self, w: &mut dyn World, at: usize, what: What) {
        if self.held[at].family.is_empty() {
            return;
        }
        let path = self.held[at].hold.path.clone();
        let frozen = w.freeze(&path, true);
        let all = w.processes(&path, false);
        for process in family::with_children(&all, &self.held[at].family) {
            w.send(process, Signal::Kill);
        }
        if frozen {
            w.freeze(&path, false);
        }
        self.lift(w, at, what);
    }
}

/// Processes that start each other, or that one of them starts.
struct Crowd {
    name: String,
    members: Vec<Pid>,
}

/// The number that comes up more than `least` times.
fn most(numbers: impl Iterator<Item = u32>, least: usize) -> Option<u32> {
    let mut times: HashMap<u32, usize> = HashMap::new();
    for number in numbers {
        *times.entry(number).or_default() += 1;
    }
    let (number, count) = times.into_iter().max_by_key(|(_, count)| *count)?;
    (count > least).then_some(number)
}

fn nearly_full(host: &Host) -> bool {
    host.tasks >= host.tasks_max.max(1) / 2
}

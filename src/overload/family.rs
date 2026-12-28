//! Which program inside a unit is the one: a terminal's service holds the
//! terminal, its shells and whatever people start in them, and only the one
//! that runs away is to stop.

use std::collections::{HashMap, HashSet};

use super::world::{Pid, Process};

/// The program and everything it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Family {
    pub name: String,
    /// It first, then the ones it started.
    pub members: Vec<Pid>,
    /// The unit goes on without it: other programs run in there, or a person
    /// sits at its terminal.
    pub apart: bool,
}

/// Programs that only start the one a unit is for, and wait.
const STARTERS: &[&str] = &[
    "docker-init",
    "tini",
    "dumb-init",
    "catatonit",
    "s6-svscan",
    "s6-supervise",
    "runsvdir",
    "runsv",
    "sh",
    "ash",
    "dash",
    "bash",
    "busybox",
    "env",
    "su",
    "sudo",
    "gosu",
    "su-exec",
    "setpriv",
    "nice",
    "ionice",
    "timeout",
    "systemd-run",
];

/// `npm start` and its like name themselves after what they run.
const RUNNERS: &[&str] = &["npm", "npx", "pnpm", "yarn"];

fn only_starts(name: &str) -> bool {
    STARTERS.contains(&name)
        || RUNNERS.iter().any(|runner| {
            name.strip_prefix(runner)
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
}

/// This share of the unit's use, in percent, makes a family the one.
const MOST: u64 = 60;

/// The smallest family that has most of what the unit uses, by `weight`.
/// None when nobody has.
pub fn find(processes: &[Process], weight: impl Fn(&Process) -> u64) -> Option<Family> {
    let index: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.pid, i))
        .collect();
    let parent = |i: usize| {
        index
            .get(&processes[i].parent)
            .copied()
            .filter(|parent| *parent != i)
    };
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); processes.len()];
    let mut roots = Vec::new();
    for i in 0..processes.len() {
        match parent(i) {
            Some(parent) => children[parent].push(i),
            None => roots.push(i),
        }
    }

    // Everyone's family, parents before children; what a loop of parents
    // would hide is left out.
    let mut order = roots.clone();
    let mut at = 0;
    while at < order.len() {
        order.extend(children[order[at]].iter().copied());
        at += 1;
    }
    let mut whole: Vec<u64> = processes.iter().map(&weight).collect();
    for &i in order.iter().rev() {
        if let Some(parent) = parent(i) {
            whole[parent] = whole[parent].saturating_add(whole[i]);
        }
    }
    let all: u64 = roots.iter().map(|&i| whole[i]).sum();
    if all == 0 {
        return None;
    }
    let has_most = |i: &usize| u128::from(whole[*i]) * 100 >= u128::from(all) * u128::from(MOST);

    let mut head = roots.iter().copied().find(has_most)?;
    while let Some(next) = children[head].iter().copied().find(has_most) {
        head = next;
    }

    let mut members = vec![head];
    let mut at = 0;
    while at < members.len() {
        members.extend(children[members[at]].iter().copied());
        at += 1;
    }
    let mut above = Vec::new();
    let mut up = parent(head);
    while let Some(i) = up {
        above.push(i);
        up = parent(i);
    }

    let neighbours = processes.len() > members.len() + above.len()
        || above.iter().any(|i| !only_starts(&processes[*i].name));
    let apart = first(processes).map(|p| p.id) != Some(processes[head].id)
        && (neighbours || (!above.is_empty() && processes[head].terminal));
    Some(Family {
        name: processes[head].name.clone(),
        members: members.into_iter().map(|i| processes[i].id).collect(),
        apart,
    })
}

/// The unit's own program is the one that came first.
fn first(processes: &[Process]) -> Option<&Process> {
    processes.iter().min_by_key(|p| (p.id.started, p.id.pid))
}

/// Whether a unit goes on when `members` stand still: its own program is not
/// one of them, and somebody is left who does more than start them.
pub fn goes_on_without(processes: &[Process], members: &[Pid]) -> bool {
    let members: HashSet<Pid> = members.iter().copied().collect();
    first(processes).is_some_and(|first| !members.contains(&first.id))
        && processes
            .iter()
            .any(|p| !members.contains(&p.id) && (p.terminal || !only_starts(&p.name)))
}

/// `members` that still run, and everything they started since.
pub fn with_children(processes: &[Process], members: &[Pid]) -> Vec<Pid> {
    let members: HashSet<Pid> = members.iter().copied().collect();
    let mut children: HashMap<u32, Vec<Pid>> = HashMap::new();
    for process in processes {
        children.entry(process.parent).or_default().push(process.id);
    }
    let mut found: Vec<Pid> = processes
        .iter()
        .map(|p| p.id)
        .filter(|id| members.contains(id))
        .collect();
    let mut known: HashSet<Pid> = found.iter().copied().collect();
    let mut at = 0;
    while at < found.len() {
        for child in children.get(&found[at].pid).into_iter().flatten() {
            if known.insert(*child) {
                found.push(*child);
            }
        }
        at += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, name: &str, memory: u64) -> Process {
        Process {
            id: Pid {
                pid,
                started: u64::from(pid),
            },
            parent,
            name: name.into(),
            memory,
            threads: 1,
            ticks: 0,
            terminal: false,
            session: 0,
            waiting: false,
        }
    }

    fn pids(family: &Family) -> Vec<u32> {
        family.members.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn a_test_in_a_terminal_is_the_one_and_its_shell_goes_on() {
        // A web terminal, two shells, an assistant, and the test it started.
        let unit = [
            process(10, 1, "uvicorn", 80),
            process(11, 10, "bash", 5),
            process(12, 10, "bash", 5),
            process(20, 12, "claude", 600),
            process(30, 20, "bash", 4),
            process(31, 30, "node", 26_000),
            process(32, 31, "esbuild", 40),
        ];
        let family = find(&unit, |p| p.memory).unwrap();
        assert_eq!(family.name, "node");
        assert_eq!(pids(&family), [31, 32]);
        assert!(family.apart);
    }

    #[test]
    fn a_command_of_an_assistant_is_apart_from_it() {
        // Nobody beside it, and no terminal: the assistant itself goes on.
        let unit = [
            process(10, 1, "server", 80),
            process(20, 10, "claude", 600),
            process(30, 20, "bash", 4),
            process(31, 30, "node", 9_000),
        ];
        let family = find(&unit, |p| p.memory).unwrap();
        assert_eq!((family.name.as_str(), family.apart), ("node", true));
    }

    #[test]
    fn workers_count_for_the_one_that_started_them() {
        let mut unit = vec![
            process(10, 1, "server", 50),
            process(20, 10, "bash", 5),
            process(21, 20, "jest", 100),
        ];
        unit.extend((0..8).map(|n| process(30 + n, 21, "node", 3_000)));
        let family = find(&unit, |p| p.memory).unwrap();
        assert_eq!(family.name, "jest");
        assert_eq!(family.members.len(), 9);
        assert!(family.apart);
    }

    #[test]
    fn a_service_that_is_the_one_itself_has_nobody_beside_it() {
        // The service's own process, and a container's behind its init.
        let alone = [process(10, 1, "server", 9_000)];
        let family = find(&alone, |p| p.memory).unwrap();
        assert!(!family.apart);
        let container = [
            process(10, 1, "docker-init", 1),
            process(11, 10, "node", 9_000),
        ];
        let family = find(&container, |p| p.memory).unwrap();
        assert_eq!((family.name.as_str(), family.apart), ("node", false));
        // A service whose first process leaks stays the unit's own program,
        // whatever helpers it has.
        // Nor do the programs that only start it count.
        let started = [
            process(10, 1, "tini", 1),
            process(11, 10, "npm start", 60),
            process(12, 11, "sh", 1),
            process(13, 12, "node", 9_000),
        ];
        assert!(!find(&started, |p| p.memory).unwrap().apart);
        let helpers = [
            process(10, 1, "mysqld", 9_000),
            process(11, 10, "helper", 5),
            process(12, 1, "watcher", 5),
        ];
        assert!(!find(&helpers, |p| p.memory).unwrap().apart);
    }

    #[test]
    fn a_program_at_somebodys_terminal_is_apart_from_the_shell() {
        let mut unit = [
            process(10, 1, "sudo", 5),
            process(11, 10, "bash", 5),
            process(12, 11, "python3", 9_000),
        ];
        assert!(!find(&unit, |p| p.memory).unwrap().apart);
        unit[2].terminal = true;
        assert!(find(&unit, |p| p.memory).unwrap().apart);
    }

    #[test]
    fn a_program_left_in_the_background_is_apart() {
        // `nohup … &`: its shell is gone, so it hangs at the top.
        let unit = [
            process(10, 1, "terminal", 80),
            process(11, 10, "bash", 5),
            process(40, 1, "node", 9_000),
        ];
        let family = find(&unit, |p| p.memory).unwrap();
        assert_eq!((family.name.as_str(), family.apart), ("node", true));
    }

    #[test]
    fn what_a_program_started_since_belongs_to_it() {
        let unit = [
            process(10, 1, "bash", 5),
            process(20, 10, "make", 5),
            process(21, 20, "cc", 5),
            process(22, 21, "cc1", 5),
            process(30, 10, "vim", 5),
        ];
        let gone = Pid {
            pid: 19,
            started: 19,
        };
        let family: Vec<u32> = with_children(&unit, &[unit[1].id, gone])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(family, [20, 21, 22]);
        assert!(with_children(&unit, &[gone]).is_empty());
    }

    #[test]
    fn nobody_is_the_one_when_many_share_it() {
        let mut unit = vec![process(10, 1, "server", 50)];
        unit.extend((0..5).map(|n| process(20 + n, 1, "worker", 1_000)));
        assert_eq!(find(&unit, |p| p.memory), None);
        assert_eq!(find(&[], |p: &Process| p.memory), None);
        assert_eq!(find(&[process(1, 0, "x", 0)], |p| p.memory), None);
        // Parents that point at each other are not followed forever.
        let looped = [process(5, 6, "a", 10), process(6, 5, "b", 10)];
        assert_eq!(find(&looped, |p| p.memory), None);
    }
}

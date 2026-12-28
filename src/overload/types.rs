//! What the guard and RAST tell each other: two small files in [`RUN_DIR`].

use serde::{Deserialize, Serialize};

/// The guard's unit, without `.service`.
pub const UNIT: &str = "rast-overload";
/// The guard's folder: root's, readable by RAST's group.
pub const RUN_DIR: &str = "/run/rast-overload";
/// What the guard does now and did lately ([`State`]), for RAST.
pub const STATE_FILE: &str = "state.json";
/// What administrators chose ([`Orders`]), from RAST.
pub const ORDERS_FILE: &str = "orders.json";
/// What the guard needs to undo its own limits after a restart.
pub const HOLDS_FILE: &str = "holds.json";
/// Beside the state while one guard takes over from another: the old one
/// leaves its limits in place.
pub const HANDOVER_FILE: &str = "handover";
/// The unit that stands still for a moment, while it does.
pub const STILL_FILE: &str = "still";
/// When the guard started lately without having ended as it should.
pub const STARTS_FILE: &str = "starts";
/// The files' format number.
pub const FORMAT: u32 = 1;
/// At most this many bytes of a file are read.
pub const FILE_CAP: u64 = 256 * 1024;
/// How many names [`Orders::never`] and [`Orders::free`] hold.
pub const MAX_NAMES: usize = 500;
/// How many events [`State`] keeps.
pub const MAX_EVENTS: usize = 40;

/// What a program took too much of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Memory,
    Disk,
    Processor,
    Processes,
}

/// How it is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// The whole unit may not take more memory than it has.
    Ceiling,
    /// The program is paused where it stood, its neighbours go on.
    Paused,
    /// The others go first at the processor.
    Yields,
    /// Its disk traffic is slowed.
    Slowed,
    /// It may not start more processes.
    Counted,
}

/// The program inside the unit that took it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Culprit {
    /// Its short name, as `ps` shows it.
    pub name: String,
    pub pid: u32,
    /// It and the programs it started.
    pub processes: u32,
}

/// One limit in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hold {
    pub id: u64,
    /// The unit's place in the cgroup tree: `system.slice/nginx.service`.
    pub path: String,
    pub kind: Kind,
    pub way: Way,
    /// Unix milliseconds.
    pub since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub culprit: Option<Culprit>,
    /// The unit goes on without it: it can be ended alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub apart: bool,
    /// What it uses: bytes of memory, bytes per second, processes, or
    /// hundredths of the whole processor.
    #[serde(default)]
    pub used: u64,
    /// What it may use, in the same measure (0: nothing to say).
    #[serde(default)]
    pub limit: u64,
    /// It was asked to end and gets a moment for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ending: bool,
}

/// Why a limit is gone, or that one began.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    Began,
    /// The shortage is over.
    Eased,
    /// The program is gone.
    Gone,
    /// The kernel ended it at its ceiling.
    Killed,
    /// An administrator let it go on.
    Freed,
    /// An administrator ended it.
    Ended,
    /// Memory is short and no single program stands out.
    Crowded,
}

/// Something that happened, numbered so that RAST tells each one once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub seq: u64,
    pub at: i64,
    pub what: What,
    /// The limit it is about; none for [`What::Crowded`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// The biggest programs then ([`What::Crowded`]): path and bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub biggest: Vec<(String, u64)>,
    /// The memory of the server and what was left of it.
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub left: u64,
}

impl Event {
    pub fn new(what: What) -> Self {
        Self {
            seq: 0,
            at: 0,
            what,
            hold: None,
            biggest: Vec::new(),
            total: 0,
            left: 0,
        }
    }

    pub fn about(what: What, hold: Hold) -> Self {
        Self {
            hold: Some(hold),
            ..Self::new(what)
        }
    }
}

/// What this server's kernel lets the guard do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Able {
    /// Limits on memory (cgroup v2).
    pub memory: bool,
    /// Knowing that programs wait for each other (`/proc/pressure`).
    pub pressure: bool,
}

/// The guard's file for RAST.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub format: u32,
    /// Which build of RAST the guard is.
    pub build: String,
    /// This run of the guard; the events' numbers go on over runs.
    pub started_at: i64,
    pub able: Able,
    pub holds: Vec<Hold>,
    pub events: Vec<Event>,
    /// The number of the last [`Order`] carried out.
    pub done: u64,
}

/// What an administrator asks for one limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wish {
    /// End the paused program.
    End,
    /// Lift the limit; [`Orders::free`] keeps it off.
    Free,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Order {
    pub seq: u64,
    pub hold: u64,
    pub wish: Wish,
}

/// RAST's file for the guard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Orders {
    pub format: u32,
    /// Names in a path (`mysql.service`, `docker-<id>.scope`,
    /// `user-1000.slice`) whose programs are never limited.
    #[serde(default)]
    pub never: Vec<String>,
    /// The same until a time (Unix milliseconds).
    #[serde(default)]
    pub free: Vec<(String, i64)>,
    #[serde(default)]
    pub orders: Vec<Order>,
}

impl Orders {
    /// A name as it can stand in the cgroup tree: nothing that leaves its
    /// folder, no control characters.
    pub fn name_ok(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 255
            && name != "."
            && name != ".."
            && !name.contains('/')
            && !name.chars().any(char::is_control)
    }

    /// Reads and checks the file's text.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let orders: Self = serde_json::from_slice(bytes).map_err(|_| "unreadable")?;
        if orders.format != FORMAT {
            return Err("another format");
        }
        if orders.never.len() > MAX_NAMES
            || orders.free.len() > MAX_NAMES
            || orders.orders.len() > MAX_NAMES
        {
            return Err("too many entries");
        }
        let names = orders
            .never
            .iter()
            .chain(orders.free.iter().map(|(name, _)| name));
        if !names.into_iter().all(|name| Self::name_ok(name)) {
            return Err("not a unit's name");
        }
        Ok(orders)
    }
}

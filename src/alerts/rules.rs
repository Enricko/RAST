//! The alert rules themselves: a pure state machine that turns what the
//! server looks like now ([`Observation`]) into alerts that start and end
//! ([`Event`]). No I/O and no clock of its own, so every rule is tested with
//! fixed inputs.
//!
//! Each alert has a key (`cpu`, `memory`, `disk:/srv`, `container:web`) and
//! moves through three steps:
//!
//! 1. **breached**: the value is over the threshold; the clock starts;
//! 2. **firing**: it stayed over the threshold for the rule's minutes; one
//!    message goes out, unless the same alert was sent less than the
//!    cooldown ago (then it goes out once the cooldown has passed, if it is
//!    still firing);
//! 3. **resolved**: the value fell [`HYSTERESIS`] points under the threshold
//!    (a container runs again); one "back to normal" message goes out when
//!    the firing one did.
//!
//! An alert sends one message when it starts and one when it ends, never a
//! stream of repeats while it lasts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::Settings;

/// Percentage points a value must fall under the threshold before a firing
/// alert counts as resolved, so a value hovering at the line does not flap.
pub const HYSTERESIS: f64 = 5.0;

/// One disk as the monitor sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Disk {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

/// One container as `docker ps -a` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub name: String,
    /// `running`, `exited`, `restarting`, `paused`, `dead`, `created`.
    pub state: String,
    /// Docker's own words, e.g. `Exited (137) 2 minutes ago` or
    /// `Up 3 hours (unhealthy)`.
    pub status: String,
}

/// What the server looks like at `now`. `None` means "not known this time"
/// (the sampler or Docker could not answer): alerts of that kind keep their
/// state instead of resolving.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub now: i64,
    /// Average CPU use since the last check, 0–100.
    pub cpu_percent: Option<f64>,
    /// Memory in use and in total, bytes.
    pub memory: Option<(u64, u64)>,
    pub disks: Option<Vec<Disk>>,
    pub containers: Option<Vec<Container>>,
    /// Whether Docker failed to list the containers (`None`: not asked, the
    /// container rule is off or Docker is not set up).
    pub docker_down: Option<bool>,
}

/// The key of the "Docker is not answering" alert.
pub const DOCKER_KEY: &str = "docker";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Firing,
    Resolved,
    Test,
}

/// An alert that started or ended.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub key: String,
    pub kind: Kind,
    /// `warning`, `error`, `success` or `info` (a notification's kind).
    pub severity: &'static str,
    pub title: String,
    pub body: String,
    /// The app that shows more: `monitor`, `applications` or
    /// [`super::deliver::OVERLOAD`].
    pub app: &'static str,
}

/// An alert that is firing now (for Control Panel).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Active {
    pub key: String,
    pub title: String,
    pub severity: &'static str,
    /// When the value first went over the threshold (ms).
    pub since: i64,
    /// Whether a message about it went out (false while a cooldown holds it).
    pub notified: bool,
}

#[derive(Debug, Clone, Default)]
struct Track {
    breach_since: Option<i64>,
    firing: bool,
    notified: bool,
    /// When a "firing" message for this key last went out.
    last_notice: Option<i64>,
    title: String,
    severity: &'static str,
}

/// What a rule found for one key this round.
struct Reading {
    breached: bool,
    cleared: bool,
    hold_ms: i64,
    firing: (String, String, &'static str),
    resolved: (String, String),
    app: &'static str,
}

/// One alert's memory as it is saved between runs of RAST.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedTrack {
    breach_since: Option<i64>,
    firing: bool,
    notified: bool,
    last_notice: Option<i64>,
    title: String,
    severity: String,
}

/// The engine's memory as saved between runs of RAST, so a restart or an
/// update neither repeats an alert that already went out nor forgets the
/// containers that were running before it (one that does not come back
/// after a reboot still alerts).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Memory {
    tracks: BTreeMap<String, SavedTrack>,
    seen_running: BTreeSet<String>,
}

/// A saved severity back as one of the words notifications know.
fn severity_word(saved: &str) -> &'static str {
    match saved {
        "error" => "error",
        "success" => "success",
        "info" => "info",
        _ => "warning",
    }
}

/// The alerts' memory between checks.
#[derive(Debug, Default)]
pub struct Engine {
    tracks: BTreeMap<String, Track>,
    /// Containers seen running (kept across restarts, see [`Memory`]): only
    /// these can "stop". One that was never seen running (made and left
    /// stopped on purpose) never alerts.
    seen_running: BTreeSet<String>,
}

const MINUTE_MS: i64 = 60_000;

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// What to save so the next run of RAST carries on from here.
    pub fn memory(&self) -> Memory {
        Memory {
            tracks: self
                .tracks
                .iter()
                .map(|(key, t)| {
                    let saved = SavedTrack {
                        breach_since: t.breach_since,
                        firing: t.firing,
                        notified: t.notified,
                        last_notice: t.last_notice,
                        title: t.title.clone(),
                        severity: t.severity.to_string(),
                    };
                    (key.clone(), saved)
                })
                .collect(),
            seen_running: self.seen_running.clone(),
        }
    }

    /// Carry on from what an earlier run saved.
    pub fn restore(&mut self, memory: Memory) {
        self.tracks = memory
            .tracks
            .into_iter()
            .map(|(key, t)| {
                let track = Track {
                    breach_since: t.breach_since,
                    firing: t.firing,
                    notified: t.notified,
                    last_notice: t.last_notice,
                    title: t.title,
                    severity: severity_word(&t.severity),
                };
                (key, track)
            })
            .collect();
        self.seen_running = memory.seen_running;
    }

    /// Forget everything (alerts were turned off).
    pub fn reset(&mut self) {
        self.tracks.clear();
        self.seen_running.clear();
    }

    /// Alerts firing now, oldest first.
    pub fn active(&self) -> Vec<Active> {
        let mut list: Vec<Active> = self
            .tracks
            .iter()
            .filter(|(_, t)| t.firing)
            .map(|(key, t)| Active {
                key: key.clone(),
                title: t.title.clone(),
                severity: t.severity,
                since: t.breach_since.unwrap_or_default(),
                notified: t.notified,
            })
            .collect();
        list.sort_by_key(|a| a.since);
        list
    }

    /// Check every rule against `obs` and return the alerts that started or
    /// ended.
    pub fn evaluate(&mut self, settings: &Settings, obs: &Observation) -> Vec<Event> {
        if !settings.enabled {
            self.reset();
            return Vec::new();
        }
        let cooldown_ms = i64::from(settings.cooldown_minutes) * MINUTE_MS;
        let mut events = Vec::new();

        // CPU
        if !settings.cpu.enabled {
            self.forget("cpu");
        } else if let Some(value) = obs.cpu_percent {
            let rule = &settings.cpu;
            let threshold = f64::from(rule.percent);
            let held = held_for(rule.minutes);
            let reading = Reading {
                breached: value >= threshold,
                cleared: value < threshold - HYSTERESIS,
                hold_ms: i64::from(rule.minutes) * MINUTE_MS,
                firing: (
                    format!("CPU above {}%{held}", rule.percent),
                    format!(
                        "CPU use is {}% (the alert is set at {}%).",
                        value.round(),
                        rule.percent
                    ),
                    "warning",
                ),
                resolved: (
                    format!("CPU back under {}%", rule.percent),
                    format!("CPU use is {}% now.", value.round()),
                ),
                app: "monitor",
            };
            events.extend(self.step(
                "cpu",
                reading,
                obs.now,
                cooldown_ms,
                settings.notify_resolved,
            ));
        }

        // Memory
        if !settings.memory.enabled {
            self.forget("memory");
        } else if let Some((used, total)) = obs.memory.filter(|(_, total)| *total > 0) {
            let rule = &settings.memory;
            let value = percent(used, total);
            let threshold = f64::from(rule.percent);
            let held = held_for(rule.minutes);
            let reading = Reading {
                breached: value >= threshold,
                cleared: value < threshold - HYSTERESIS,
                hold_ms: i64::from(rule.minutes) * MINUTE_MS,
                firing: (
                    format!("Memory above {}%{held}", rule.percent),
                    format!(
                        "{} of {} memory is in use ({}%).",
                        human_bytes(used),
                        human_bytes(total),
                        value.round()
                    ),
                    "warning",
                ),
                resolved: (
                    format!("Memory back under {}%", rule.percent),
                    format!(
                        "{} of {} memory is in use ({}%).",
                        human_bytes(used),
                        human_bytes(total),
                        value.round()
                    ),
                ),
                app: "monitor",
            };
            events.extend(self.step(
                "memory",
                reading,
                obs.now,
                cooldown_ms,
                settings.notify_resolved,
            ));
        }

        // Disks: one alert per mount point.
        if !settings.disk.enabled {
            self.forget("disk:");
        } else if let Some(disks) = &obs.disks {
            let rule = &settings.disk;
            let threshold = f64::from(rule.percent);
            let mut seen = BTreeSet::new();
            for disk in disks.iter().filter(|d| d.total > 0) {
                let key = format!("disk:{}", disk.mount);
                seen.insert(key.clone());
                let value = percent(disk.used, disk.total);
                let free = disk.total.saturating_sub(disk.used);
                let reading = Reading {
                    breached: value >= threshold,
                    cleared: value < threshold - HYSTERESIS,
                    hold_ms: i64::from(rule.minutes) * MINUTE_MS,
                    firing: (
                        format!("Disk {} is {}% full", disk.mount, value.round()),
                        format!(
                            "{} free of {} (the alert is set at {}%).",
                            human_bytes(free),
                            human_bytes(disk.total),
                            rule.percent
                        ),
                        if value >= 95.0 { "error" } else { "warning" },
                    ),
                    resolved: (
                        format!("Disk {} back under {}%", disk.mount, rule.percent),
                        format!(
                            "{} free of {} ({}% full).",
                            human_bytes(free),
                            human_bytes(disk.total),
                            value.round()
                        ),
                    ),
                    app: "monitor",
                };
                events.extend(self.step(
                    &key,
                    reading,
                    obs.now,
                    cooldown_ms,
                    settings.notify_resolved,
                ));
            }
            // A disk that is no longer mounted: forget it quietly.
            self.tracks
                .retain(|key, _| !key.starts_with("disk:") || seen.contains(key));
        }

        // Containers: one alert per container that was running and is not,
        // and one when Docker itself stops answering (then every container
        // alert keeps its state until it answers again).
        if !settings.containers.enabled {
            self.forget("container:");
            self.forget(DOCKER_KEY);
            self.seen_running.clear();
        } else {
            if let Some(down) = obs.docker_down {
                let rule = &settings.containers;
                let held = held_for(rule.minutes);
                let reading = Reading {
                    breached: down,
                    cleared: !down,
                    hold_ms: i64::from(rule.minutes) * MINUTE_MS,
                    firing: (
                        "Docker is not answering".to_string(),
                        format!(
                            "RAST could not list the containers{held}. Container alerts wait until Docker answers again."
                        ),
                        "error",
                    ),
                    resolved: (
                        "Docker is answering again".to_string(),
                        "Container alerts are back on.".to_string(),
                    ),
                    app: "applications",
                };
                events.extend(self.step(
                    DOCKER_KEY,
                    reading,
                    obs.now,
                    cooldown_ms,
                    settings.notify_resolved,
                ));
            }
            if let Some(containers) = &obs.containers {
                let rule = &settings.containers;
                let present: BTreeSet<&str> = containers.iter().map(|c| c.name.as_str()).collect();
                // Removed containers are forgotten, never reported as stopped.
                self.seen_running
                    .retain(|name| present.contains(name.as_str()));
                let mut seen = BTreeSet::new();
                for container in containers {
                    let name = container.name.as_str();
                    if rule.ignore.iter().any(|ignored| ignored == name) {
                        continue;
                    }
                    let state = container.state.to_ascii_lowercase();
                    if state == "running" {
                        self.seen_running.insert(name.to_string());
                    }
                    if !self.seen_running.contains(name) {
                        continue;
                    }
                    let key = format!("container:{name}");
                    seen.insert(key.clone());
                    let (down, what) = container_down(&state, &container.status);
                    let reading = Reading {
                    breached: down,
                    cleared: !down,
                    hold_ms: i64::from(rule.minutes) * MINUTE_MS,
                    firing: (
                        format!("Container {name} {what}"),
                        format!(
                            "Docker says: {}. If you stopped it on purpose, you can ignore this or add it to the ignore list.",
                            if container.status.is_empty() {
                                &container.state
                            } else {
                                &container.status
                            }
                        ),
                        "error",
                    ),
                    resolved: (
                        format!("Container {name} is running again"),
                        format!("Docker says: {}.", container.status),
                    ),
                    app: "applications",
                };
                    events.extend(self.step(
                        &key,
                        reading,
                        obs.now,
                        cooldown_ms,
                        settings.notify_resolved,
                    ));
                }
                self.tracks
                    .retain(|key, _| !key.starts_with("container:") || seen.contains(key));
            }
        }

        events
    }

    fn forget(&mut self, prefix: &str) {
        self.tracks.retain(|key, _| !key.starts_with(prefix));
    }

    fn step(
        &mut self,
        key: &str,
        reading: Reading,
        now: i64,
        cooldown_ms: i64,
        notify_resolved: bool,
    ) -> Option<Event> {
        let track = self.tracks.entry(key.to_string()).or_default();
        if track.firing {
            if reading.cleared {
                track.firing = false;
                track.breach_since = None;
                let told = std::mem::take(&mut track.notified);
                if told && notify_resolved {
                    let (title, body) = reading.resolved;
                    return Some(Event {
                        key: key.to_string(),
                        kind: Kind::Resolved,
                        severity: "success",
                        title,
                        body,
                        app: reading.app,
                    });
                }
                return None;
            }
        } else if reading.breached {
            let since = *track.breach_since.get_or_insert(now);
            if now.saturating_sub(since) >= reading.hold_ms {
                track.firing = true;
                track.notified = false;
            }
        } else {
            track.breach_since = None;
        }
        if track.firing {
            // Keep the words current (a disk filling further, a new status).
            track.title = reading.firing.0.clone();
            track.severity = reading.firing.2;
            let cooled = track
                .last_notice
                .is_none_or(|at| now.saturating_sub(at) >= cooldown_ms);
            if !track.notified && cooled {
                track.notified = true;
                track.last_notice = Some(now);
                let (title, body, severity) = reading.firing;
                return Some(Event {
                    key: key.to_string(),
                    kind: Kind::Firing,
                    severity,
                    title,
                    body,
                    app: reading.app,
                });
            }
        }
        None
    }
}

/// Is this container down, and how to say so.
fn container_down(state: &str, status: &str) -> (bool, &'static str) {
    match state {
        "exited" | "dead" => (true, "stopped"),
        "restarting" => (true, "keeps restarting"),
        "running" if status.to_ascii_lowercase().contains("(unhealthy)") => (true, "is unhealthy"),
        _ => (false, ""),
    }
}

fn held_for(minutes: u32) -> String {
    match minutes {
        0 => String::new(),
        1 => " for a minute".to_string(),
        n => format!(" for {n} minutes"),
    }
}

fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
    }
}

/// `1.5 GB`, `820 MB` (decimal units, as Docker and most disk tools print).
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{} {}", value.round(), UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn settings() -> Settings {
        Settings::default()
    }

    fn at(minutes: i64) -> i64 {
        1_700_000_000_000 + minutes * MINUTE_MS
    }

    fn cpu(minute: i64, value: f64) -> Observation {
        Observation {
            now: at(minute),
            cpu_percent: Some(value),
            ..Default::default()
        }
    }

    fn disk(minute: i64, used_gb: u64) -> Observation {
        Observation {
            now: at(minute),
            disks: Some(vec![Disk {
                mount: "/srv".into(),
                used: used_gb * GB,
                total: 100 * GB,
            }]),
            ..Default::default()
        }
    }

    fn containers(minute: i64, list: &[(&str, &str, &str)]) -> Observation {
        Observation {
            now: at(minute),
            containers: Some(
                list.iter()
                    .map(|(name, state, status)| Container {
                        name: (*name).into(),
                        state: (*state).into(),
                        status: (*status).into(),
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn cpu_fires_only_after_staying_high_for_the_rules_minutes() {
        let s = settings(); // 90 % for 5 minutes
        let mut engine = Engine::new();
        assert!(engine.evaluate(&s, &cpu(0, 95.0)).is_empty());
        assert!(engine.evaluate(&s, &cpu(3, 97.0)).is_empty());
        let events = engine.evaluate(&s, &cpu(5, 96.0));
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].key, "cpu");
        assert_eq!(events[0].kind, Kind::Firing);
        assert_eq!(events[0].title, "CPU above 90% for 5 minutes");
        assert_eq!(events[0].app, "monitor");
        // It does not repeat while it lasts.
        assert!(engine.evaluate(&s, &cpu(6, 99.0)).is_empty());
        assert!(engine.evaluate(&s, &cpu(200, 99.0)).is_empty());
        assert_eq!(engine.active().len(), 1);
        assert_eq!(engine.active()[0].since, at(0));
    }

    #[test]
    fn a_dip_under_the_threshold_restarts_the_clock() {
        let s = settings();
        let mut engine = Engine::new();
        engine.evaluate(&s, &cpu(0, 95.0));
        engine.evaluate(&s, &cpu(3, 50.0));
        assert!(engine.evaluate(&s, &cpu(5, 95.0)).is_empty());
        assert!(engine.evaluate(&s, &cpu(9, 95.0)).is_empty());
        assert_eq!(engine.evaluate(&s, &cpu(10, 95.0)).len(), 1);
    }

    #[test]
    fn resolving_needs_the_value_well_under_the_line() {
        let s = settings();
        let mut engine = Engine::new();
        engine.evaluate(&s, &cpu(0, 95.0));
        assert_eq!(engine.evaluate(&s, &cpu(5, 95.0)).len(), 1);
        // 88 % is under 90 but inside the 5-point band: still firing.
        assert!(engine.evaluate(&s, &cpu(6, 88.0)).is_empty());
        assert_eq!(engine.active().len(), 1);
        let events = engine.evaluate(&s, &cpu(7, 40.0));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, Kind::Resolved);
        assert_eq!(events[0].severity, "success");
        assert_eq!(events[0].title, "CPU back under 90%");
        assert!(engine.active().is_empty());
    }

    #[test]
    fn the_cooldown_holds_back_a_flapping_alert_until_it_has_passed() {
        let mut s = settings();
        s.disk.minutes = 0;
        s.cooldown_minutes = 60;
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&s, &disk(0, 95)).len(), 1);
        assert_eq!(engine.evaluate(&s, &disk(1, 10)).len(), 1, "resolved");
        // Full again ten minutes later: inside the cooldown, nothing is sent,
        // but Control Panel shows it as firing.
        assert!(engine.evaluate(&s, &disk(10, 95)).is_empty());
        assert_eq!(engine.active().len(), 1);
        assert!(!engine.active()[0].notified);
        // Resolving an alert nobody heard about sends nothing either.
        assert!(engine.evaluate(&s, &disk(20, 10)).is_empty());
        assert!(engine.evaluate(&s, &disk(30, 95)).is_empty());
        // Still full once the hour has passed: now it goes out.
        let events = engine.evaluate(&s, &disk(60, 96));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, Kind::Firing);
        assert_eq!(events[0].severity, "error", "96 % full is an error");
        assert_eq!(events[0].title, "Disk /srv is 96% full");
        assert_eq!(
            events[0].body,
            "4.0 GB free of 100 GB (the alert is set at 90%)."
        );
    }

    #[test]
    fn resolved_messages_can_be_turned_off() {
        let mut s = settings();
        s.notify_resolved = false;
        s.disk.minutes = 0;
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&s, &disk(0, 92)).len(), 1);
        assert!(engine.evaluate(&s, &disk(1, 10)).is_empty());
        assert!(engine.active().is_empty());
    }

    #[test]
    fn an_unmounted_disk_is_forgotten_quietly() {
        let mut s = settings();
        s.disk.minutes = 0;
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&s, &disk(0, 95)).len(), 1);
        let gone = Observation {
            now: at(1),
            disks: Some(Vec::new()),
            ..Default::default()
        };
        assert!(engine.evaluate(&s, &gone).is_empty());
        assert!(engine.active().is_empty());
    }

    #[test]
    fn unknown_readings_keep_the_alert_as_it_was() {
        let mut s = settings();
        s.disk.minutes = 0;
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&s, &disk(0, 95)).len(), 1);
        let unknown = Observation {
            now: at(1),
            ..Default::default()
        };
        assert!(engine.evaluate(&s, &unknown).is_empty());
        assert_eq!(engine.active().len(), 1);
    }

    #[test]
    fn memory_uses_the_share_in_use() {
        let mut s = settings();
        s.memory.minutes = 0;
        let mut engine = Engine::new();
        let obs = Observation {
            now: at(0),
            memory: Some((15 * GB, 16 * GB)),
            ..Default::default()
        };
        let events = engine.evaluate(&s, &obs);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Memory above 90%");
        assert_eq!(events[0].body, "15.0 GB of 16.0 GB memory is in use (94%).");
    }

    #[test]
    fn only_containers_seen_running_can_stop() {
        let mut s = settings();
        s.containers.minutes = 0;
        let mut engine = Engine::new();
        // `old` was stopped before RAST looked: never an alert.
        let first = containers(
            0,
            &[
                ("web", "running", "Up 2 hours"),
                ("old", "exited", "Exited (0) 3 days ago"),
            ],
        );
        assert!(engine.evaluate(&s, &first).is_empty());
        let crashed = containers(
            1,
            &[
                ("web", "exited", "Exited (137) 5 seconds ago"),
                ("old", "exited", "Exited (0) 3 days ago"),
            ],
        );
        let events = engine.evaluate(&s, &crashed);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].key, "container:web");
        assert_eq!(events[0].title, "Container web stopped");
        assert_eq!(events[0].app, "applications");
        assert!(events[0].body.contains("Exited (137)"));
        let back = containers(2, &[("web", "running", "Up 3 seconds")]);
        let events = engine.evaluate(&s, &back);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Container web is running again");
    }

    #[test]
    fn container_minutes_let_a_quick_restart_pass_silently() {
        let s = settings(); // 1 minute
        let mut engine = Engine::new();
        engine.evaluate(&s, &containers(0, &[("db", "running", "Up 1 hour")]));
        assert!(engine
            .evaluate(
                &s,
                &containers(1, &[("db", "restarting", "Restarting (1) 1 second ago")])
            )
            .is_empty());
        assert!(engine
            .evaluate(&s, &containers(1, &[("db", "running", "Up 2 seconds")]))
            .is_empty());
        // Down for longer than a minute does alert.
        engine.evaluate(
            &s,
            &containers(3, &[("db", "restarting", "Restarting (1)")]),
        );
        let events = engine.evaluate(
            &s,
            &containers(4, &[("db", "restarting", "Restarting (1)")]),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Container db keeps restarting");
    }

    #[test]
    fn unhealthy_and_removed_and_ignored_containers() {
        let mut s = settings();
        s.containers.minutes = 0;
        s.containers.ignore = vec!["batch".into()];
        let mut engine = Engine::new();
        engine.evaluate(
            &s,
            &containers(
                0,
                &[
                    ("api", "running", "Up 1 hour (healthy)"),
                    ("batch", "running", "Up 1 minute"),
                ],
            ),
        );
        let events = engine.evaluate(
            &s,
            &containers(
                1,
                &[
                    ("api", "running", "Up 1 hour (unhealthy)"),
                    ("batch", "exited", "Exited (0)"),
                ],
            ),
        );
        assert_eq!(
            events.len(),
            1,
            "the ignored container stays quiet: {events:?}"
        );
        assert_eq!(events[0].title, "Container api is unhealthy");
        // Removing a container is no alert and ends its alert quietly.
        assert!(engine.evaluate(&s, &containers(2, &[])).is_empty());
        assert!(engine.active().is_empty());
        // A paused container is not down.
        engine.evaluate(&s, &containers(3, &[("cache", "running", "Up")]));
        assert!(engine
            .evaluate(
                &s,
                &containers(4, &[("cache", "paused", "Up 1 minute (Paused)")])
            )
            .is_empty());
    }

    #[test]
    fn turning_a_rule_or_all_alerts_off_forgets_them() {
        let mut s = settings();
        s.disk.minutes = 0;
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&s, &disk(0, 95)).len(), 1);
        s.disk.enabled = false;
        assert!(engine.evaluate(&s, &disk(1, 95)).is_empty());
        assert!(engine.active().is_empty());
        s.disk.enabled = true;
        assert_eq!(
            engine.evaluate(&s, &disk(2, 95)).len(),
            1,
            "a new alert after turning back on"
        );
        s.enabled = false;
        assert!(engine.evaluate(&s, &disk(3, 95)).is_empty());
        assert!(engine.active().is_empty());
    }

    #[test]
    fn a_restart_neither_repeats_alerts_nor_forgets_running_containers() {
        let mut s = settings();
        s.containers.minutes = 0;
        let mut engine = Engine::new();
        let mut both = containers(0, &[("web", "running", "Up 2 hours")]);
        both.disks = disk(0, 95).disks;
        // The disk alert goes out once; `web` is seen running.
        assert_eq!(engine.evaluate(&s, &both).len(), 1);

        // RAST restarts (an update, a reboot) and carries on from its saved memory.
        let saved = serde_json::to_string(&engine.memory()).unwrap();
        let mut restarted = Engine::new();
        restarted.restore(serde_json::from_str(&saved).unwrap());
        assert_eq!(restarted.active(), engine.active());

        // The disk is still full: no second message.
        let mut after = containers(8, &[("web", "exited", "Exited (1) 1 minute ago")]);
        after.disks = disk(8, 95).disks;
        let events = restarted.evaluate(&s, &after);
        // `web` was running before the restart and did not come back.
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].key, "container:web");
    }

    #[test]
    fn docker_not_answering_is_an_alert_of_its_own() {
        let mut s = settings();
        s.containers.minutes = 2;
        let mut engine = Engine::new();
        let up = |minute: i64| {
            let mut obs = containers(minute, &[("web", "running", "Up")]);
            obs.docker_down = Some(false);
            obs
        };
        let down = |minute: i64| Observation {
            now: at(minute),
            docker_down: Some(true),
            ..Default::default()
        };
        assert!(engine.evaluate(&s, &up(0)).is_empty());
        // A short hiccup passes silently.
        assert!(engine.evaluate(&s, &down(1)).is_empty());
        assert!(engine.evaluate(&s, &up(2)).is_empty());
        // Down for the rule's minutes: one alert, and `web` keeps its state.
        assert!(engine.evaluate(&s, &down(3)).is_empty());
        let events = engine.evaluate(&s, &down(5));
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].key, DOCKER_KEY);
        assert_eq!(events[0].title, "Docker is not answering");
        assert!(engine.evaluate(&s, &down(6)).is_empty());
        let events = engine.evaluate(&s, &up(7));
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].title, "Docker is answering again");
        // Turning the container rule off forgets it.
        engine.evaluate(&s, &down(8));
        engine.evaluate(&s, &down(11));
        s.containers.enabled = false;
        engine.evaluate(&s, &down(12));
        assert!(engine.active().is_empty());
    }

    #[test]
    fn bytes_read_like_disk_tools() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1_500_000), "1.5 MB");
        assert_eq!(human_bytes(250 * GB), "250 GB");
        assert_eq!(human_bytes(2_000 * GB), "2.0 TB");
    }
}

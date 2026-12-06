//! The sleep policy of `docs/BROWSER-DESIGN.md` §16.4: GPUs whose reads can
//! wake them (NVIDIA through NVML, AMD through sysfs) are never read while
//! asleep, and rest for 30 s once they read idle twice, so that the monitor
//! does not keep a laptop's GPU awake around the clock.
//!
//! A pure state machine: the caller passes the monotonic time and what
//! `power/runtime_status` says, and does the reading itself.
//!
//! | State | Each tick | Next |
//! | --- | --- | --- |
//! | `Reading` | read | two idle reads in a row start a rest |
//! | `Resting` | not read, shown idle | suspended: `Asleep`; still active after 30 s: `Held`, read at once |
//! | `Held` | read | after 5 min, two idle reads: `Resting` again |
//! | `Asleep` | not read | active again: `Reading`, read at once |

use std::time::{Duration, Instant};

use super::readings::{Rtd3, RuntimePm, RuntimeStatus};

/// How long a GPU rests unread.
pub const REST: Duration = Duration::from_secs(30);
/// How long a held GPU is read before it may rest again.
pub const HELD_FOR: Duration = Duration::from_secs(5 * 60);
/// Idle reads in a row that start a rest.
pub const IDLE_READS: u8 = 2;
/// A load or video engine at or below this is idle (percent).
pub const IDLE_PERCENT: f64 = 2.0;

/// Where a GPU is in the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchState {
    Reading,
    Resting,
    Held,
    Asleep,
}

/// What the caller learned about the device before this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    /// `power/runtime_status`; None when unknown.
    pub status: Option<RuntimeStatus>,
    /// Runtime PM is on. Without it the policy is off: every tick reads.
    pub managed: bool,
}

impl Observation {
    /// Runtime PM counts as on when `power/control` is `auto`, the status is
    /// known and NVIDIA's `Runtime D3 status` (given for NVIDIA GPUs) does
    /// not say disabled.
    pub fn from_power(pm: RuntimePm, rtd3: Option<Rtd3>) -> Self {
        Self {
            status: pm.status,
            managed: pm.enabled && pm.status.is_some() && rtd3 != Some(Rtd3::Disabled),
        }
    }
}

/// What to do this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    /// Read the GPU now, then call `Watch::record` with the result.
    pub read: bool,
    pub state: WatchState,
}

/// Idle means the load and the video engine are both at or below 2 %; a
/// value the GPU does not offer counts as idle.
pub fn is_idle(load: Option<f64>, video: Option<f64>) -> bool {
    load.is_none_or(|v| v <= IDLE_PERCENT) && video.is_none_or(|v| v <= IDLE_PERCENT)
}

/// One GPU's policy state.
#[derive(Debug, Clone)]
pub struct Watch {
    state: WatchState,
    idle_reads: u8,
    /// The last tick saw runtime PM on; without it nothing rests.
    managed: bool,
    /// When the current `Resting` or `Held` state began.
    since: Option<Instant>,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

impl Watch {
    pub fn new() -> Self {
        Self {
            state: WatchState::Reading,
            idle_reads: 0,
            managed: true,
            since: None,
        }
    }

    pub fn state(&self) -> WatchState {
        self.state
    }

    fn enter(&mut self, state: WatchState, now: Instant) {
        self.state = state;
        self.idle_reads = 0;
        self.since = matches!(state, WatchState::Resting | WatchState::Held).then_some(now);
    }

    /// Decides this tick.
    pub fn tick(&mut self, now: Instant, seen: Observation) -> Tick {
        self.managed = seen.managed;
        if !seen.managed {
            // No runtime PM: nothing sleeps, so every tick reads.
            if self.state != WatchState::Reading {
                self.enter(WatchState::Reading, now);
            }
            // A device that is suspended anyway is still not woken.
            let suspended = seen.status == Some(RuntimeStatus::Suspended);
            return Tick {
                read: !suspended,
                state: if suspended {
                    WatchState::Asleep
                } else {
                    WatchState::Reading
                },
            };
        }
        if seen.status == Some(RuntimeStatus::Suspended) {
            if self.state != WatchState::Asleep {
                self.enter(WatchState::Asleep, now);
            }
            return Tick {
                read: false,
                state: WatchState::Asleep,
            };
        }
        match self.state {
            WatchState::Asleep => {
                if seen.status == Some(RuntimeStatus::Active) {
                    self.enter(WatchState::Reading, now);
                    return Tick {
                        read: true,
                        state: WatchState::Reading,
                    };
                }
            }
            WatchState::Resting => {
                let rested = self
                    .since
                    .is_some_and(|since| now.saturating_duration_since(since) >= REST);
                if rested {
                    // Awake after a rest: someone else holds it.
                    self.enter(WatchState::Held, now);
                    return Tick {
                        read: true,
                        state: WatchState::Held,
                    };
                }
            }
            WatchState::Reading | WatchState::Held => {
                return Tick {
                    read: true,
                    state: self.state,
                };
            }
        }
        Tick {
            read: false,
            state: self.state,
        }
    }

    /// Records the result of a read that `tick` asked for.
    pub fn record(&mut self, now: Instant, idle: bool) {
        if !self.managed {
            return;
        }
        match self.state {
            WatchState::Reading => {
                self.idle_reads = if idle { self.idle_reads + 1 } else { 0 };
                if self.idle_reads >= IDLE_READS {
                    self.enter(WatchState::Resting, now);
                }
            }
            WatchState::Held => {
                let long_enough = self
                    .since
                    .is_some_and(|since| now.saturating_duration_since(since) >= HELD_FOR);
                self.idle_reads = if idle && long_enough {
                    self.idle_reads + 1
                } else {
                    0
                };
                if self.idle_reads >= IDLE_READS {
                    self.enter(WatchState::Resting, now);
                }
            }
            WatchState::Resting | WatchState::Asleep => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE: Observation = Observation {
        status: Some(RuntimeStatus::Active),
        managed: true,
    };
    const SUSPENDED: Observation = Observation {
        status: Some(RuntimeStatus::Suspended),
        managed: true,
    };

    fn secs(base: Instant, s: u64) -> Instant {
        base + Duration::from_secs(s)
    }

    /// A watch that has just started to rest, at `base`.
    fn resting(base: Instant) -> Watch {
        let mut w = Watch::new();
        for t in [0, 5] {
            assert!(w.tick(secs(base, t), ACTIVE).read);
            w.record(secs(base, t), true);
        }
        assert_eq!(w.state(), WatchState::Resting);
        w
    }

    #[test]
    fn asleep_is_never_read() {
        let base = Instant::now();
        let mut w = Watch::new();
        for t in 0..20 {
            let tick = w.tick(secs(base, t * 5), SUSPENDED);
            assert_eq!(
                tick,
                Tick {
                    read: false,
                    state: WatchState::Asleep
                }
            );
        }
        // Even a GPU that is read every tick is not woken when it sleeps.
        let mut w = Watch::new();
        let unmanaged = Observation {
            status: Some(RuntimeStatus::Suspended),
            managed: false,
        };
        assert!(!w.tick(base, unmanaged).read);
    }

    #[test]
    fn two_idle_reads_start_a_rest() {
        let base = Instant::now();
        let mut w = Watch::new();
        assert!(w.tick(base, ACTIVE).read);
        w.record(base, true);
        assert_eq!(
            w.state(),
            WatchState::Reading,
            "one idle read is not enough"
        );
        assert!(w.tick(secs(base, 5), ACTIVE).read);
        w.record(secs(base, 5), true);
        assert_eq!(w.state(), WatchState::Resting);
        for t in [10, 15, 20, 25, 34] {
            let tick = w.tick(secs(base, t), ACTIVE);
            assert_eq!(
                tick,
                Tick {
                    read: false,
                    state: WatchState::Resting
                },
                "t={t}"
            );
        }
    }

    #[test]
    fn a_rest_ends_when_the_gpu_sleeps() {
        let base = Instant::now();
        let mut w = resting(base);
        let tick = w.tick(secs(base, 20), SUSPENDED);
        assert_eq!(
            tick,
            Tick {
                read: false,
                state: WatchState::Asleep
            }
        );
        // Woken by someone else: read at once, and the count starts over.
        let tick = w.tick(secs(base, 25), ACTIVE);
        assert_eq!(
            tick,
            Tick {
                read: true,
                state: WatchState::Reading
            }
        );
        w.record(secs(base, 25), true);
        assert_eq!(w.state(), WatchState::Reading);
        // `resuming` is not yet active: no read.
        let mut w = resting(base);
        w.tick(secs(base, 6), SUSPENDED);
        let resuming = Observation {
            status: Some(RuntimeStatus::Other),
            managed: true,
        };
        assert!(!w.tick(secs(base, 7), resuming).read);
    }

    #[test]
    fn awake_after_a_rest_means_held() {
        let base = Instant::now();
        let mut w = resting(base);
        // 5 s + 30 s after the second idle read.
        assert!(!w.tick(secs(base, 34), ACTIVE).read);
        let tick = w.tick(secs(base, 35), ACTIVE);
        assert_eq!(
            tick,
            Tick {
                read: true,
                state: WatchState::Held
            }
        );
        assert!(w.tick(secs(base, 40), ACTIVE).read, "held GPUs are read");
    }

    #[test]
    fn held_gpus_rest_again_after_five_minutes() {
        let base = Instant::now();
        let mut w = resting(base);
        w.tick(secs(base, 35), ACTIVE);
        assert_eq!(w.state(), WatchState::Held);
        // Idle reads inside the first 5 minutes do not count.
        for t in (40..335).step_by(5) {
            assert!(w.tick(secs(base, t), ACTIVE).read);
            w.record(secs(base, t), true);
            assert_eq!(w.state(), WatchState::Held, "t={t}");
        }
        // After 5 min in held (entered at 35 s): two idle reads rest again.
        assert!(w.tick(secs(base, 335), ACTIVE).read);
        w.record(secs(base, 335), true);
        assert_eq!(w.state(), WatchState::Held);
        assert!(w.tick(secs(base, 340), ACTIVE).read);
        w.record(secs(base, 340), true);
        assert_eq!(w.state(), WatchState::Resting);
        assert!(!w.tick(secs(base, 345), ACTIVE).read);
    }

    #[test]
    fn busy_reads_reset_the_idle_count() {
        let base = Instant::now();
        let mut w = Watch::new();
        for (t, idle) in [(0, true), (5, false), (10, true), (15, false)] {
            assert!(w.tick(secs(base, t), ACTIVE).read);
            w.record(secs(base, t), idle);
            assert_eq!(w.state(), WatchState::Reading, "t={t}");
        }
        for t in [20, 25] {
            w.tick(secs(base, t), ACTIVE);
            w.record(secs(base, t), true);
        }
        assert_eq!(w.state(), WatchState::Resting);
        // Idle is decided by load and the video engine.
        assert!(is_idle(Some(2.0), Some(0.0)));
        assert!(is_idle(None, None));
        assert!(!is_idle(Some(2.1), None));
        assert!(!is_idle(Some(0.0), Some(7.0)));
    }

    #[test]
    fn without_runtime_pm_every_tick_reads() {
        let base = Instant::now();
        let mut w = Watch::new();
        let on = Observation::from_power(
            RuntimePm {
                status: Some(RuntimeStatus::Active),
                enabled: false,
            },
            None,
        );
        assert!(!on.managed);
        for t in 0..10 {
            assert!(w.tick(secs(base, t * 5), on).read);
            w.record(secs(base, t * 5), true);
            assert_eq!(w.state(), WatchState::Reading);
        }
        // NVIDIA with Runtime D3 disabled is the same, even with control auto.
        let nv = Observation::from_power(
            RuntimePm {
                status: Some(RuntimeStatus::Active),
                enabled: true,
            },
            Some(Rtd3::Disabled),
        );
        assert!(!nv.managed);
        let fine = Observation::from_power(
            RuntimePm {
                status: Some(RuntimeStatus::Active),
                enabled: true,
            },
            Some(Rtd3::Fine),
        );
        assert!(fine.managed);
        // An unknown status cannot be managed.
        let unknown = Observation::from_power(
            RuntimePm {
                status: None,
                enabled: true,
            },
            None,
        );
        assert!(!unknown.managed && w.tick(base, unknown).read);
    }
}

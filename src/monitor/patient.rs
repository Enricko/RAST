//! Readings of things that may take their time to answer: a temperature
//! sensor behind a busy controller (an SSD's can take a minute, several
//! times a day), the space of a network folder whose server is gone.
//!
//! Each kind is read by a thread of its own. Whoever wants to know waits for
//! a moment at most and then gets what was read last, so one slow sensor
//! never holds up RAST: the monitor's lock is what every page's live stream
//! needs to start.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How long whoever asks waits for a fresh reading.
const MOMENT: Duration = Duration::from_millis(150);

struct State<T> {
    /// Somebody asked for a new reading.
    wanted: bool,
    /// When the reading that is going on began.
    since: Option<Instant>,
    last: Option<(T, Instant)>,
    /// Readings that came to their end.
    done: u64,
    closed: bool,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads one kind of thing in a thread of its own, one reading at a time.
pub struct Patient<T> {
    shared: Arc<Shared<T>>,
}

impl<T: Clone + Send + 'static> Patient<T> {
    /// `read` runs in the thread `name` (at most 15 letters), which ends with this.
    pub fn new(name: &str, mut read: impl FnMut() -> T + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                wanted: false,
                since: None,
                last: None,
                done: 0,
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let mine = shared.clone();
        let work = move || {
            let mut state = mine.lock();
            loop {
                if state.closed {
                    return;
                }
                if !state.wanted {
                    state = mine
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                }
                state.wanted = false;
                state.since = Some(Instant::now());
                drop(state);
                let value = read();
                state = mine.lock();
                state.last = Some((value, Instant::now()));
                state.since = None;
                state.done += 1;
                mine.changed.notify_all();
            }
        };
        if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(work) {
            tracing::warn!(name, %error, "a reading thread did not start");
        }
        Self { shared }
    }

    /// A fresh reading, or the last one when this one takes longer than a
    /// moment (none: there was none yet); and how old it is.
    pub fn read(&self) -> Option<(T, Duration)> {
        let mut state = self.shared.lock();
        let late = state.since.is_some_and(|at| at.elapsed() >= MOMENT);
        if !late {
            let before = state.done;
            state.wanted = true;
            self.shared.changed.notify_all();
            state = self
                .shared
                .changed
                .wait_timeout_while(state, MOMENT, |state| state.done == before)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state
            .last
            .as_ref()
            .map(|(value, at)| (value.clone(), at.elapsed()))
    }
}

impl<T> Drop for Patient<T> {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_reading_that_takes_long_holds_nobody_up() {
        let (answer, answers) = mpsc::channel::<u32>();
        let slow = Patient::new("test-slow", move || answers.recv().unwrap_or(0));
        // Nothing was read yet, and the first answer takes long.
        let start = Instant::now();
        assert!(slow.read().is_none());
        assert!(start.elapsed() >= MOMENT);
        // From then on nobody waits for it: a hundred would take a hundred
        // moments. (A busy computer takes some for nothing.)
        let start = Instant::now();
        for _ in 0..100 {
            assert!(slow.read().is_none());
        }
        assert!(start.elapsed() < 30 * MOMENT);
        // It answers in the end: that is the last reading.
        answer.send(41).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while slow.shared.lock().done == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        answer.send(42).unwrap();
        assert_eq!(slow.read().map(|(value, _)| value), Some(42));
        // It takes long again: the last one, and how old it is.
        std::thread::sleep(Duration::from_millis(20));
        let (value, age) = slow.read().unwrap();
        assert_eq!(value, 42);
        assert!(age >= Duration::from_millis(20));
        drop(answer);
    }

    #[test]
    fn a_quick_reading_is_fresh() {
        let mut count = 0;
        let quick = Patient::new("test-quick", move || {
            count += 1;
            count
        });
        for expected in 1..=20 {
            assert_eq!(quick.read().map(|(value, _)| value), Some(expected));
        }
    }

    #[test]
    fn its_thread_ends_with_it() {
        struct Tell(mpsc::Sender<()>);
        impl Drop for Tell {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (gone, ended) = mpsc::channel();
        let tell = Tell(gone);
        let reader = Patient::new("test-ends", move || {
            let _keep = &tell;
            7
        });
        assert_eq!(reader.read().map(|(value, _)| value), Some(7));
        drop(reader);
        ended.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

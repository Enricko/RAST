//! Totals that take a walk through a whole folder to know, kept for a while.
//!
//! A home folder with development caches has hundreds of thousands of files:
//! on a hard disk one walk takes half a minute of nothing but seeking, and
//! the desktop's storage widget asks every minute, in every browser.
//!
//! A walk is a task of its own: a browser that gives up on its request (after
//! a restart nothing is cached and a walk can take minutes) leaves it going,
//! and whoever asks next waits for the same one. If it ended with the request
//! its total would be lost while the walk itself went on, and every new
//! request would add another walk to a disk that is already too slow.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::error::{AppError, AppResult};

/// How long a total holds while nothing says that files changed.
const HOLDS: Duration = Duration::from_secs(10 * 60);
/// The next walk waits for this many times what the last one took: at most
/// one part in so many of the disk's time goes to it...
const PAUSE: u32 = 60;
/// ...and for less of it when files changed since.
const PAUSE_CHANGED: u32 = 20;
/// A walk this quick is not worth an old answer.
const QUICK: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
struct Last<T> {
    at: Instant,
    took: Duration,
    /// What its asker knew then ([`Counted::get`]).
    mark: i64,
    total: T,
}

impl<T> Last<T> {
    /// Whether its walk began at `asked` or later.
    fn since(&self, asked: Instant) -> bool {
        self.at - self.took >= asked
    }

    fn holds(&self, mark: i64, now: Instant) -> bool {
        let pause = if self.mark == mark {
            HOLDS.max(self.took * PAUSE)
        } else {
            self.took * PAUSE_CHANGED
        };
        now.duration_since(self.at) < pause
    }
}

/// One such total.
#[derive(Debug)]
pub struct Counted<T> {
    last: Mutex<Option<Last<T>>>,
    /// Held during a walk: there is one at a time.
    walking: tokio::sync::Mutex<()>,
}

impl<T> Default for Counted<T> {
    fn default() -> Self {
        Self {
            last: Mutex::new(None),
            walking: tokio::sync::Mutex::new(()),
        }
    }
}

impl<T: Clone + Send + 'static> Counted<T> {
    /// What was counted before, while it holds.
    fn held(&self, mark: i64) -> Option<T> {
        self.last()
            .filter(|last| last.holds(mark, Instant::now()))
            .map(|last| last.total)
    }

    fn last(&self) -> Option<Last<T>> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Only with `walking` held, and from a task of its own.
    async fn walk(&self, mark: i64, count: impl FnOnce() -> T + Send + 'static) -> AppResult<T> {
        let began = Instant::now();
        let total = tokio::task::spawn_blocking(count)
            .await
            .map_err(AppError::from)?;
        let at = Instant::now();
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Last {
            at,
            took: at - began,
            mark,
            total: total.clone(),
        });
        Ok(total)
    }

    /// The total: as counted before while that holds, else from `count` (it
    /// blocks). After a slow walk the one before is the answer, and the new
    /// one goes on for whoever asks next. `mark` changes when files did, as
    /// far as RAST knows (the bytes it has on its books).
    pub async fn get(
        self: &Arc<Self>,
        mark: i64,
        count: impl FnOnce() -> T + Send + 'static,
    ) -> AppResult<T> {
        if let Some(last) = self.last() {
            if last.holds(mark, Instant::now()) {
                return Ok(last.total);
            }
            if last.took > QUICK {
                let counted = self.clone();
                tokio::spawn(async move { counted.renew(mark, count).await });
                return Ok(last.total);
            }
        }
        let counted = self.clone();
        tokio::spawn(async move {
            let _alone = counted.walking.lock().await;
            // Someone counted while this waited.
            match counted.held(mark) {
                Some(total) => Ok(total),
                None => counted.walk(mark, count).await,
            }
        })
        .await
        .map_err(AppError::from)?
    }

    /// Count again when the last total no longer holds, for nobody who waits:
    /// `None` when it does or a walk is on its way. Call it from a task of its
    /// own.
    pub async fn renew(
        &self,
        mark: i64,
        count: impl FnOnce() -> T + Send + 'static,
    ) -> AppResult<Option<T>> {
        let Ok(_alone) = self.walking.try_lock() else {
            return Ok(None);
        };
        if self.held(mark).is_some() {
            return Ok(None);
        }
        self.walk(mark, count).await.map(Some)
    }

    /// The total as it is now: from a walk that begins after this was asked,
    /// one for everyone who waits. Also whether this call made that walk. Call
    /// it from a task of its own.
    pub async fn fresh(&self, count: impl FnOnce() -> T + Send + 'static) -> AppResult<(T, bool)> {
        let asked = Instant::now();
        let _alone = self.walking.lock().await;
        if let Some(last) = self.last().filter(|last| last.since(asked)) {
            return Ok((last.total, false));
        }
        Ok((self.walk(0, count).await?, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn counter() -> (
        Arc<AtomicU32>,
        impl Fn(u64) -> Box<dyn FnOnce() -> u32 + Send>,
    ) {
        let walks = Arc::new(AtomicU32::new(0));
        let seen = walks.clone();
        let count = move |ms: u64| {
            let walks = walks.clone();
            Box::new(move || {
                std::thread::sleep(Duration::from_millis(ms));
                walks.fetch_add(1, Ordering::SeqCst) + 1
            }) as Box<dyn FnOnce() -> u32 + Send>
        };
        (seen, count)
    }

    #[test]
    fn a_total_holds_longer_the_longer_it_took() {
        let at = Instant::now();
        let last = |took| Last {
            at,
            took: Duration::from_secs(took),
            mark: 1,
            total: 0,
        };
        let later = |secs| at + Duration::from_secs(secs);
        // Nothing changed: ten minutes, or sixty times a slow walk.
        assert!(last(1).holds(1, later(599)));
        assert!(!last(1).holds(1, later(601)));
        assert!(last(30).holds(1, later(1799)));
        // Files changed: soon for a small folder, later for a big one.
        assert!(!last(0).holds(2, later(1)));
        assert!(last(30).holds(2, later(599)));
        assert!(!last(30).holds(2, later(601)));
    }

    #[tokio::test]
    async fn asking_again_does_not_walk_again() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        for _ in 0..5 {
            assert_eq!(total.get(1, count(0)).await.unwrap(), 1);
        }
        assert_eq!(walks.load(Ordering::SeqCst), 1);
        // A small folder is counted at once when its files changed.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(total.get(2, count(0)).await.unwrap(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_at_once_share_one_walk() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        let asked: Vec<_> = (0..8)
            .map(|_| {
                let (total, count) = (total.clone(), count(100));
                tokio::spawn(async move { total.get(1, count).await.unwrap() })
            })
            .collect();
        for one in asked {
            assert_eq!(one.await.unwrap(), 1);
        }
        assert_eq!(walks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_walk_outlives_the_requests_that_gave_up_on_it() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        // Ends when told to, however slow this machine is.
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let counted = count(0);
        let long = move || {
            let _ = ended.recv();
            counted()
        };
        let soon = Duration::from_millis(20);
        assert!(tokio::time::timeout(soon, total.get(1, long))
            .await
            .is_err());
        for _ in 0..4 {
            let gave_up = tokio::time::timeout(soon, total.get(1, count(0))).await;
            assert!(gave_up.is_err());
        }
        end.send(()).unwrap();
        // The next one gets what the first one's walk counted.
        assert_eq!(total.get(1, count(0)).await.unwrap(), 1);
        assert_eq!(walks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_fresh_total_is_counted_after_it_was_asked_for() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        assert_eq!(total.fresh(count(0)).await.unwrap(), (1, true));
        assert_eq!(total.fresh(count(0)).await.unwrap(), (2, true));
        // These ask during a walk: it may have missed what they ask about, so
        // one more is made, for all of them.
        let (began, begun) = tokio::sync::oneshot::channel::<()>();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let counted = count(0);
        let first = tokio::spawn({
            let total = total.clone();
            async move {
                let long = move || {
                    let _ = began.send(());
                    let _ = ended.recv();
                    counted()
                };
                total.fresh(long).await.unwrap()
            }
        });
        begun.await.unwrap();
        let mut later: Vec<_> = (0..6).map(|_| Box::pin(total.fresh(count(0)))).collect();
        for one in &mut later {
            // Asked, and waiting for the walk.
            assert!(tokio::time::timeout(Duration::from_millis(5), one)
                .await
                .is_err());
        }
        end.send(()).unwrap();
        assert_eq!(first.await.unwrap(), (3, true));
        let mut made = 0;
        for one in later {
            let (counted, walked) = one.await.unwrap();
            assert_eq!(counted, 4);
            made += u32::from(walked);
        }
        assert_eq!(made, 1);
        assert_eq!(walks.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn renewing_leaves_a_total_that_holds() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        assert_eq!(total.renew(0, count(0)).await.unwrap(), Some(1));
        assert_eq!(total.renew(0, count(0)).await.unwrap(), None);
        let _walking = total.walking.lock().await;
        assert_eq!(total.renew(1, count(0)).await.unwrap(), None);
        assert_eq!(walks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn after_a_slow_walk_the_old_total_answers_while_the_new_one_is_made() {
        let (walks, count) = counter();
        let total = Arc::new(Counted::default());
        assert_eq!(total.get(1, count(0)).await.unwrap(), 1);
        // As if that had taken long, and files changed a good while later.
        if let Some(last) = total.last.lock().unwrap().as_mut() {
            last.took = QUICK * 2;
            last.at = Instant::now() - last.took * PAUSE_CHANGED;
        }
        assert_eq!(total.get(2, count(0)).await.unwrap(), 1);
        for _ in 0..400 {
            if walks.load(Ordering::SeqCst) == 2 && total.last().unwrap().total == 2 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("it was not counted again");
    }
}

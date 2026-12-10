use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

#[derive(Default)]
struct State {
    paused: bool,
    running: usize,
    queued: usize,
}

#[derive(Default)]
pub struct RunActivity {
    state: Mutex<State>,
    changed: Notify,
}

pub struct RunGuard {
    activity: Arc<RunActivity>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut state = self.activity.lock();
        state.running = state.running.saturating_sub(1);
    }
}

struct Waiting<'a> {
    activity: &'a RunActivity,
    armed: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.activity.lock();
            state.queued = state.queued.saturating_sub(1);
        }
    }
}

impl RunActivity {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn pause(&self) {
        self.lock().paused = true;
    }

    pub fn resume(&self) {
        self.lock().paused = false;
        self.changed.notify_waiters();
    }

    pub fn is_paused(&self) -> bool {
        self.lock().paused
    }

    pub fn running(&self) -> usize {
        self.lock().running
    }

    pub fn queued(&self) -> usize {
        self.lock().queued
    }

    pub async fn begin(self: &Arc<Self>) -> RunGuard {
        self.lock().queued += 1;
        let mut waiting = Waiting { activity: self, armed: true };
        loop {
            let mut wake = pin!(self.changed.notified());
            wake.as_mut().enable();
            {
                let mut state = self.lock();
                if !state.paused {
                    state.queued = state.queued.saturating_sub(1);
                    state.running += 1;
                    waiting.armed = false;
                    return RunGuard { activity: Arc::clone(self) };
                }
            }
            wake.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[tokio::test]
    async fn an_open_gate_counts_runs_until_their_guard_drops() {
        let activity = RunActivity::new();
        let guard = activity.begin().await;
        assert_eq!((activity.running(), activity.queued()), (1, 0));
        drop(guard);
        assert_eq!(activity.running(), 0);
    }

    #[tokio::test]
    async fn a_paused_gate_queues_new_runs_and_lets_them_start_on_resume() {
        let activity = RunActivity::new();
        activity.pause();
        assert!(activity.is_paused());
        let waiting = tokio::spawn({
            let activity = activity.clone();
            async move { activity.begin().await }
        });
        settle().await;
        assert_eq!((activity.running(), activity.queued()), (0, 1));
        activity.resume();
        let guard = tokio::time::timeout(Duration::from_secs(2), waiting).await.unwrap().unwrap();
        assert_eq!((activity.running(), activity.queued()), (1, 0));
        drop(guard);
    }

    #[tokio::test]
    async fn pausing_never_stops_a_run_that_already_started() {
        let activity = RunActivity::new();
        let guard = activity.begin().await;
        activity.pause();
        assert_eq!(activity.running(), 1);
        drop(guard);
        assert_eq!(activity.running(), 0);
    }

    #[tokio::test]
    async fn an_abandoned_wait_leaves_the_queue() {
        let activity = RunActivity::new();
        activity.pause();
        let waiting = tokio::spawn({
            let activity = activity.clone();
            async move { activity.begin().await }
        });
        settle().await;
        assert_eq!(activity.queued(), 1);
        waiting.abort();
        settle().await;
        assert_eq!(activity.queued(), 0);
    }
}

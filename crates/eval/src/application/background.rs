use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;

use super::ports::EvalError;

pub trait EvalExecutor: Send + Sync {
    fn run(&self, repo: Option<String>) -> BoxFuture<'_, Result<(), EvalError>>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackgroundEvalState {
    pub running: bool,
    pub last_error: Option<String>,
}

fn lock(state: &Mutex<BackgroundEvalState>) -> MutexGuard<'_, BackgroundEvalState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct BackgroundEvalRunner {
    executor: Arc<dyn EvalExecutor>,
    state: Arc<Mutex<BackgroundEvalState>>,
}

impl BackgroundEvalRunner {
    pub fn new(executor: Arc<dyn EvalExecutor>) -> Self {
        Self { executor, state: Arc::new(Mutex::new(BackgroundEvalState::default())) }
    }

    pub fn state(&self) -> BackgroundEvalState {
        lock(&self.state).clone()
    }

    pub fn start(&self, repo: Option<String>) -> Result<(), EvalError> {
        {
            let mut guard = lock(&self.state);
            if guard.running {
                return Err(EvalError::Busy("an eval run is already in progress".into()));
            }
            guard.running = true;
            guard.last_error = None;
        }
        let executor = self.executor.clone();
        let state = self.state.clone();
        tokio::spawn(async move {
            let outcome = tokio::spawn(async move { executor.run(repo).await })
                .await
                .unwrap_or_else(|e| Err(EvalError::Runner(format!("the eval run stopped unexpectedly: {e}"))));
            let last_error = outcome.err().map(|e| e.to_string());
            if let Some(error) = &last_error {
                eprintln!("qgate eval: the background run failed: {error}");
            }
            *lock(&state) = BackgroundEvalState { running: false, last_error };
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::Notify;

    use super::*;

    struct BlockingExecutor {
        gate: Arc<Notify>,
        fail: Option<String>,
    }

    impl EvalExecutor for BlockingExecutor {
        fn run(&self, _repo: Option<String>) -> BoxFuture<'_, Result<(), EvalError>> {
            let gate = self.gate.clone();
            let fail = self.fail.clone();
            Box::pin(async move {
                gate.notified().await;
                match fail {
                    Some(msg) => Err(EvalError::Runner(msg)),
                    None => Ok(()),
                }
            })
        }
    }

    #[tokio::test]
    async fn rejects_concurrent_runs_and_records_last_error() {
        let gate = Arc::new(Notify::new());
        let runner = BackgroundEvalRunner::new(Arc::new(BlockingExecutor {
            gate: gate.clone(),
            fail: Some("model offline".into()),
        }));
        assert!(!runner.state().running);

        runner.start(None).unwrap();
        assert!(runner.state().running);
        assert!(matches!(runner.start(None), Err(EvalError::Busy(_))));

        gate.notify_one();
        for _ in 0..50 {
            if !runner.state().running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let final_state = runner.state();
        assert!(!final_state.running);
        assert_eq!(final_state.last_error.as_deref(), Some("model offline"));
    }
}

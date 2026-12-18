use std::sync::Arc;

use qgate_eval::application::{CheckModelEval, EvalError, EvalStore, ModelEval};
use qgate_settings::application::ModelEvidence;

type OpenStore = Box<dyn Fn() -> Result<Arc<dyn EvalStore>, EvalError> + Send + Sync>;

pub struct StoredModelEvals {
    open: OpenStore,
    prompt_hash: fn() -> String,
}

impl StoredModelEvals {
    pub fn new(
        open: impl Fn() -> Result<Arc<dyn EvalStore>, EvalError> + Send + Sync + 'static,
        prompt_hash: fn() -> String,
    ) -> Self {
        Self { open: Box::new(open), prompt_hash }
    }
}

impl ModelEvidence for StoredModelEvals {
    fn concern(&self, in_use: &str, candidate: &str) -> Option<String> {
        let found = (self.open)()
            .and_then(|store| CheckModelEval::new(store).execute(in_use, candidate, &(self.prompt_hash)()));
        match found {
            Ok(ModelEval::Passed { .. }) => None,
            Ok(ModelEval::Regressed { run_id }) => {
                Some(format!("llm.model: {candidate} did worse than its baseline in eval run #{run_id}"))
            }
            Ok(ModelEval::Missing) => Some(format!(
                "llm.model: {candidate} has no full eval with the current prompts (`qgate eval --model {candidate}` measures it)"
            )),
            Err(e) => {
                eprintln!("qgate: warning: cannot check the evals of {candidate}: {e}");
                Some(format!("llm.model: the stored evals of {candidate} could not be read"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_eval::domain::fixtures::score;
    use qgate_eval::domain::run::EvalRun;
    use qgate_eval::infrastructure::SqliteEvalStore;
    use qgate_history::application::RunProvenance;

    const PROMPTS: &str = "current prompts";

    fn save(store: &SqliteEvalStore, model: &str, caught: &[bool]) {
        let provenance = RunProvenance {
            model: model.into(),
            cli: "claude".into(),
            cli_version: "1.0".into(),
            prompt_hash: PROMPTS.into(),
        };
        let results = vec![score("a", 0, caught, 0)];
        store.save(&EvalRun::new(chrono::Utc::now(), provenance, 1, false, results)).unwrap();
    }

    #[test]
    fn only_a_model_measured_as_good_as_the_one_in_use_raises_no_concern() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteEvalStore::open(dir.path().join("qgate.db")).unwrap());
        save(&store, "in-use", &[true, true]);
        save(&store, "good", &[true, true]);
        save(&store, "bad", &[true, false]);
        let evals = StoredModelEvals::new(move || Ok(store.clone() as Arc<dyn EvalStore>), || PROMPTS.into());

        assert_eq!(evals.concern("in-use", "good"), None);
        assert!(evals.concern("in-use", "bad").unwrap().contains("eval run #3"));
        assert!(evals.concern("in-use", "new").unwrap().contains("no full eval"));
    }

    #[test]
    fn unreadable_evals_are_a_concern_and_do_not_leak_details() {
        let evals = StoredModelEvals::new(|| Err(EvalError::Storage("secret path".into())), || PROMPTS.into());

        let concern = evals.concern("in-use", "new").unwrap();

        assert!(concern.contains("could not be read") && !concern.contains("secret path"));
    }
}

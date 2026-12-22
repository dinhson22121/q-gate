use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::TimeZone;

use super::*;
use crate::application::test_support::fixed_clock;
use crate::domain::case::CaseRuleScope;

const REPO: &str = "/repos/shop";

fn rule(title: &str) -> LearnedRule {
    LearnedRule {
        scope: CaseRuleScope::Repository,
        title: title.into(),
        description: "d".into(),
        scope_globs: Vec::new(),
        example_files: vec!["src/example.rs".into()],
    }
}

fn file(path: &str, content: &str) -> CodeFile {
    CodeFile { path: path.into(), content: content.into() }
}

#[derive(Default)]
struct FakeLearner {
    rules: Mutex<Vec<LearnedRule>>,
    built_at: Mutex<Option<DateTime<Utc>>>,
    learned: Mutex<u32>,
    fails: AtomicBool,
}

impl FakeLearner {
    fn result(&self, cost_usd: f64) -> Learned {
        let files = vec![file("src/other.rs", "other\n"), file("src/example.rs", "example\n")];
        Learned { rules: self.rules.lock().unwrap().clone(), files, cost_usd }
    }
}

impl RuleLearner for FakeLearner {
    fn learn<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async move {
            if self.fails.load(Ordering::SeqCst) {
                return Err(EvalError::Runner("rules failed".into()));
            }
            *self.learned.lock().unwrap() += 1;
            Ok(self.result(1.0))
        })
    }

    fn current<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async move { Ok(self.result(0.0)) })
    }

    fn built_at<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Option<DateTime<Utc>>, EvalError>> {
        Box::pin(async move { Ok(*self.built_at.lock().unwrap()) })
    }
}

#[derive(Default)]
struct FakeCaseModel {
    fails: AtomicBool,
    asked: Mutex<Vec<(Vec<String>, Vec<String>)>>,
}

impl RuleCaseModel for FakeCaseModel {
    fn write_cases<'a>(
        &'a self,
        rules: &'a [LearnedRule],
        files: &'a [CodeFile],
    ) -> BoxFuture<'a, Result<Costed<Vec<RuleCaseDraft>>, EvalError>> {
        Box::pin(async move {
            let titles = rules.iter().map(|r| r.title.clone()).collect();
            self.asked.lock().unwrap().push((titles, files.iter().map(|f| f.path.clone()).collect()));
            if self.fails.load(Ordering::SeqCst) {
                return Err(EvalError::Runner("cases failed".into()));
            }
            let drafts =
                (1..).zip(rules).filter(|(_, rule)| rule.title != "Untestable").map(|(rule_number, _)| RuleCaseDraft {
                    rule_number,
                    breaking: file("src/new.rs", "bad()\n"),
                    quote: "bad()".into(),
                    following: file("src/fine.rs", "good()\n"),
                });
            Ok(Costed { value: drafts.collect(), cost_usd: 0.5 })
        })
    }
}

#[derive(Default)]
struct MemoryCases {
    learned: Mutex<Option<LearnedCases>>,
    cases: Mutex<Vec<NewCase>>,
}

impl LearnedCaseStore for MemoryCases {
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError> {
        Ok(Box::new(()))
    }

    fn load(&self) -> Result<Option<LearnedCases>, EvalError> {
        Ok(self.learned.lock().unwrap().clone())
    }

    fn save(&self, learned: &LearnedCases) -> Result<(), EvalError> {
        *self.learned.lock().unwrap() = Some(learned.clone());
        Ok(())
    }

    fn put_case(&self, case: &NewCase) -> Result<(), EvalError> {
        self.cases.lock().unwrap().push(case.clone());
        Ok(())
    }

    fn remove_case(&self, case_id: &str) -> Result<(), EvalError> {
        self.cases.lock().unwrap().retain(|case| case.case.id != case_id);
        Ok(())
    }
}

struct FakeEnvironment {
    model: Arc<FakeCaseModel>,
    store: Arc<MemoryCases>,
    automatic: bool,
}

impl LearnEnvironment for FakeEnvironment {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>> {
        Box::pin(async { Ok(vec![BaseRepo { name: "Shop".into(), path: PathBuf::from(REPO) }]) })
    }

    fn model(&self) -> Result<Arc<dyn RuleCaseModel>, EvalError> {
        Ok(self.model.clone())
    }

    fn store(&self, _repo_name: &str) -> Arc<dyn LearnedCaseStore> {
        self.store.clone()
    }

    fn is_automatic(&self) -> bool {
        self.automatic
    }
}

struct Harness {
    learner: Arc<FakeLearner>,
    model: Arc<FakeCaseModel>,
    store: Arc<MemoryCases>,
    service: Arc<LearnFromRepo>,
}

fn harness(titles: &[&str], automatic: bool) -> Harness {
    let learner = Arc::new(FakeLearner::default());
    *learner.rules.lock().unwrap() = titles.iter().map(|t| rule(t)).collect();
    let (model, store) = (Arc::new(FakeCaseModel::default()), Arc::new(MemoryCases::default()));
    let environment = FakeEnvironment { model: model.clone(), store: store.clone(), automatic };
    let service = Arc::new(LearnFromRepo::new(learner.clone(), Arc::new(environment), fixed_clock()));
    Harness { learner, model, store, service }
}

#[tokio::test]
async fn one_build_makes_the_rules_and_a_linked_case_for_each() {
    let h = harness(&["No SQL", "Untestable"], false);

    let learned = h.service.run(REPO, LearnScope::RulesAndCases).await.unwrap();

    assert_eq!(learned.cases.len(), 1);
    assert_eq!(learned.without_case, ["Untestable"]);
    assert_eq!((learned.rules_cost_usd, learned.cases_cost_usd), (1.0, 0.5));
    assert_eq!(h.service.view(REPO).await.unwrap().state, LearnState::default());
    let cases = h.store.cases.lock().unwrap();
    assert_eq!(cases[0].case.id, "shop-rule-no-sql");
    assert_eq!(cases[0].case.rule.as_ref().unwrap().repo.as_deref(), Some(REPO));
    assert!(cases[0].patch.contains("+bad()") && cases[0].patch.contains("+good()"));
    let asked = h.model.asked.lock().unwrap();
    assert_eq!(asked[0].1, ["src/example.rs", "src/other.rs"], "the shared sample, examples of the rules first");
}

#[tokio::test]
async fn failed_cases_keep_the_rules_and_can_be_retried_alone() {
    let h = harness(&["No SQL"], false);
    h.model.fails.store(true, Ordering::SeqCst);

    assert!(h.service.run(REPO, LearnScope::RulesAndCases).await.is_err());
    let view = h.service.view(REPO).await.unwrap();
    assert!(view.state.last_error.unwrap().contains("cases failed"));
    assert_eq!(view.learned.unwrap().without_case, ["No SQL"]);

    h.model.fails.store(false, Ordering::SeqCst);
    let learned = h.service.run(REPO, LearnScope::CasesOnly).await.unwrap();
    assert_eq!(*h.learner.learned.lock().unwrap(), 1, "the rules are not learned again");
    assert_eq!((learned.cases.len(), learned.rules_cost_usd), (1, 1.0));
}

#[tokio::test]
async fn unchanged_rules_keep_their_case_and_removed_rules_lose_it() {
    let h = harness(&["Keep", "Drop"], false);
    h.service.run(REPO, LearnScope::RulesAndCases).await.unwrap();
    *h.learner.rules.lock().unwrap() = vec![rule("Keep"), rule("New")];

    let learned = h.service.run(REPO, LearnScope::RulesAndCases).await.unwrap();

    let ids: Vec<&str> = learned.cases.iter().map(|c| c.case_id.as_str()).collect();
    assert_eq!(ids, ["shop-rule-keep", "shop-rule-new"]);
    assert_eq!(h.model.asked.lock().unwrap()[1].0, ["New"]);
    assert_eq!(h.store.cases.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn many_rules_are_asked_in_parts() {
    let titles: Vec<String> = (0..10).map(|n| format!("Rule {n}")).collect();
    let h = harness(&titles.iter().map(String::as_str).collect::<Vec<_>>(), false);
    let learned = h.service.run(REPO, LearnScope::RulesAndCases).await.unwrap();
    assert_eq!(learned.cases.len(), 10);
    assert_eq!(h.model.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn unknown_or_foreign_repositories_and_rule_failures_are_reported() {
    let h = harness(&["No SQL"], false);
    assert!(matches!(h.service.view("/etc").await, Err(EvalError::NotFound(_))));
    h.learner.fails.store(true, Ordering::SeqCst);
    assert!(h.service.run(REPO, LearnScope::RulesAndCases).await.is_err());
    assert!(h.service.view(REPO).await.unwrap().state.last_error.unwrap().contains("rules failed"));
    h.store.save(&LearnedCases { repo_path: "/other/shop".into(), ..LearnedCases::default() }).unwrap();
    assert!(matches!(h.service.start(REPO, LearnScope::CasesOnly).await, Err(EvalError::InvalidInput(_))));
}

#[tokio::test]
async fn automatic_learning_runs_only_when_enabled_and_due() {
    let off = harness(&["No SQL"], false);
    assert!(off.service.poll(&mut FailedLearns::new()).await.is_empty());

    let h = harness(&["No SQL"], true);
    let mut failed = FailedLearns::new();
    assert_eq!(h.service.poll(&mut failed).await, [REPO]);
    assert_eq!(*h.learner.learned.lock().unwrap(), 1);

    *h.learner.built_at.lock().unwrap() = Some(Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap());
    assert!(h.service.poll(&mut failed).await.is_empty(), "the cases already cover these rules");

    *h.learner.built_at.lock().unwrap() = Some(Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap());
    h.learner.rules.lock().unwrap().push(rule("New"));
    h.model.fails.store(true, Ordering::SeqCst);
    assert!(h.service.poll(&mut failed).await.is_empty());
    let asked = h.model.asked.lock().unwrap().len();
    assert!(h.service.poll(&mut failed).await.is_empty());
    assert_eq!(h.model.asked.lock().unwrap().len(), asked, "a failure is not repeated at once");
}

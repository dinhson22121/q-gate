use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;

const REPO: &str = "/repos/shop";

type Tree = BTreeMap<String, String>;

#[derive(Default)]
struct FakeCodebase {
    commits: Mutex<Vec<(String, Tree)>>,
}

impl FakeCodebase {
    fn commit(&self, id: &str, files: &[(&str, &str)]) {
        let tree = files.iter().map(|(path, content)| (path.to_string(), content.to_string())).collect();
        self.commits.lock().unwrap().push((id.into(), tree));
    }

    fn forget(&self, id: &str) {
        self.commits.lock().unwrap().retain(|(commit, _)| commit != id);
    }

    fn tree(&self, id: &str) -> Option<Tree> {
        self.commits.lock().unwrap().iter().find(|(commit, _)| commit == id).map(|(_, tree)| tree.clone())
    }
}

impl Codebase for FakeCodebase {
    fn tip<'a>(&'a self, _: &'a Path, _: &'a str) -> BoxFuture<'a, Result<String, EvalError>> {
        let tip = self.commits.lock().unwrap().last().unwrap().0.clone();
        Box::pin(async move { Ok(tip) })
    }

    fn paths<'a>(&'a self, _: &'a Path, commit: &'a str) -> BoxFuture<'a, Result<Vec<String>, EvalError>> {
        let paths = self.tree(commit).unwrap().into_keys().collect();
        Box::pin(async move { Ok(paths) })
    }

    fn read<'a>(
        &'a self,
        _: &'a Path,
        commit: &'a str,
        paths: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<CodeFile>, EvalError>> {
        let tree = self.tree(commit).unwrap();
        let files =
            paths.iter().map(|path| CodeFile { path: path.clone(), content: tree[path.as_str()].clone() }).collect();
        Box::pin(async move { Ok(files) })
    }

    fn changes<'a>(
        &'a self,
        _: &'a Path,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<Option<CodeChanges>, EvalError>> {
        let changes = self.tree(from).zip(self.tree(to)).map(|(before, after)| CodeChanges {
            modified: after
                .iter()
                .filter(|(path, content)| before.get(*path).is_some_and(|old| old != *content))
                .map(|(path, _)| path.clone())
                .collect(),
            deleted: before.keys().filter(|path| !after.contains_key(*path)).cloned().collect(),
        });
        Box::pin(async move { Ok(changes) })
    }
}

/// Puts each file in a section named after it; the second reader disagrees with texts that start with "doubtful".
#[derive(Default)]
struct FakeModel {
    splits: Mutex<Vec<Vec<String>>>,
    extracted: Mutex<Vec<String>>,
    fail_on: Mutex<Option<String>>,
    doubtful: bool,
    one_part: bool,
    gaps: Vec<&'static str>,
    refute_asked: Mutex<Vec<String>>,
}

impl FakeModel {
    fn extracted(&self) -> Vec<String> {
        std::mem::take(&mut *self.extracted.lock().unwrap())
    }
}

impl BaseModel for FakeModel {
    fn split<'a>(
        &'a self,
        request: &'a SplitRequest<'a>,
    ) -> BoxFuture<'a, Result<Costed<Vec<SectionDraft>>, EvalError>> {
        let files: Vec<String> = request.files.iter().map(|file| file.path.clone()).collect();
        self.splits.lock().unwrap().push(files.clone());
        if self.one_part {
            let all = SectionDraft { id: "all".into(), title: "All".into(), files, context: Vec::new() };
            return Box::pin(async move { Ok(Costed { value: vec![all], cost_usd: 1.0 }) });
        }
        let drafts = files
            .into_iter()
            .map(|path| SectionDraft {
                id: path.trim_end_matches(".go").into(),
                title: path.clone(),
                files: vec![path],
                context: vec!["db.go".into()],
            })
            .collect();
        Box::pin(async move { Ok(Costed { value: drafts, cost_usd: 1.0 }) })
    }

    fn extract<'a>(
        &'a self,
        code: &'a SectionCode<'a>,
    ) -> BoxFuture<'a, Result<Costed<Vec<DraftCriterion>>, EvalError>> {
        let file = &code.files[0];
        if self.fail_on.lock().unwrap().as_deref() == Some(file.path.as_str()) {
            return Box::pin(async { Err(EvalError::Runner("usage limit".into())) });
        }
        self.extracted.lock().unwrap().push(file.path.clone());
        let prefix = if self.doubtful { "doubtful" } else { "works" };
        let criterion = DraftCriterion {
            text: format!("{prefix} {}", file.path),
            expect: ExpectedStatus::Met,
            file: file.path.clone(),
            quote: file.content.clone(),
        };
        let gaps = self.gaps.iter().map(|gap| DraftCriterion {
            text: gap.to_string(),
            expect: ExpectedStatus::NotMet,
            ..criterion.clone()
        });
        let criteria = std::iter::once(criterion.clone()).chain(gaps).collect();
        Box::pin(async move { Ok(Costed { value: criteria, cost_usd: 1.0 }) })
    }

    fn judge<'a>(
        &'a self,
        _: &'a SectionCode<'a>,
        criteria: &'a [String],
    ) -> BoxFuture<'a, Result<Costed<Vec<Judgment>>, EvalError>> {
        let judge = |text: &String| match text.split(' ').next() {
            Some("doubtful") => Judgment::Unclear,
            Some("gap") => Judgment::NotMet,
            _ => Judgment::Met,
        };
        let judgments = criteria.iter().map(judge).collect();
        Box::pin(async move { Ok(Costed { value: judgments, cost_usd: 1.0 }) })
    }

    fn refute<'a>(
        &'a self,
        _: &'a SectionCode<'a>,
        criteria: &'a [String],
    ) -> BoxFuture<'a, Result<Costed<Vec<Judgment>>, EvalError>> {
        self.refute_asked.lock().unwrap().extend(criteria.iter().cloned());
        let check = |text: &String| match text.rsplit(' ').next() {
            Some("guarded") => Judgment::Met,
            Some("unsure") => Judgment::Unclear,
            _ => Judgment::NotMet,
        };
        let judgments = criteria.iter().map(check).collect();
        Box::pin(async move { Ok(Costed { value: judgments, cost_usd: 1.0 }) })
    }
}

#[derive(Default)]
struct MemoryBase {
    base: Mutex<Option<EvalBase>>,
    cases: Mutex<BTreeMap<String, String>>,
    criteria: Mutex<Vec<String>>,
}

impl MemoryBase {
    fn case_ids(&self) -> Vec<String> {
        self.cases.lock().unwrap().keys().cloned().collect()
    }

    fn edit(&self, id: &str) {
        self.cases.lock().unwrap().insert(id.into(), "edited".into());
    }
}

impl BaseStore for MemoryBase {
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError> {
        Ok(Box::new(()))
    }

    fn load(&self) -> Result<Option<EvalBase>, EvalError> {
        Ok(self.base.lock().unwrap().clone())
    }

    fn save(&self, base: &EvalBase) -> Result<(), EvalError> {
        *self.base.lock().unwrap() = Some(base.clone());
        Ok(())
    }

    fn case_hash(&self, case_id: &str) -> Result<Option<String>, EvalError> {
        Ok(self.cases.lock().unwrap().get(case_id).cloned())
    }

    fn put_case(&self, case: &NewCase) -> Result<String, EvalError> {
        self.cases.lock().unwrap().insert(case.case.id.clone(), case.patch.clone());
        self.criteria.lock().unwrap().extend(case.case.criteria.iter().map(|criterion| criterion.text.clone()));
        Ok(case.patch.clone())
    }

    fn remove_case(&self, case_id: &str) -> Result<(), EvalError> {
        self.cases.lock().unwrap().remove(case_id);
        Ok(())
    }
}

struct Quiet;

impl BuildProgress for Quiet {
    fn note(&self, _: &str) {}
}

#[derive(Default)]
struct Fixture {
    codebase: Arc<FakeCodebase>,
    model: Arc<FakeModel>,
    store: Arc<MemoryBase>,
}

impl Fixture {
    fn first_commit() -> Self {
        let fixture = Self::default();
        fixture.codebase.commit("c1", &[("login.go", "login"), ("orders.go", "orders"), ("db.go", "db")]);
        fixture
    }

    fn use_case(&self) -> BuildEvalBase {
        BuildEvalBase::new(self.codebase.clone(), self.model.clone(), self.store.clone())
    }

    async fn build(&self) -> Result<BuildSummary, EvalError> {
        self.use_case().execute(&options(), &Quiet).await
    }

    fn checkpoint(&self) -> String {
        self.store.load().unwrap().unwrap().commit
    }
}

fn options() -> BuildOptions {
    BuildOptions {
        repo_name: "shop".into(),
        repo_path: REPO.into(),
        base_branch: "main".into(),
        max_sections: 10,
        rebuild: false,
        now: DateTime::UNIX_EPOCH,
    }
}

#[tokio::test]
async fn the_first_build_reads_every_source_file_and_stores_the_checkpoint() {
    let fixture = Fixture::first_commit();

    let summary = fixture.build().await.unwrap();

    assert_eq!(summary.built, ["shop-db", "shop-login", "shop-orders"]);
    assert_eq!(fixture.store.case_ids(), ["shop-db", "shop-login", "shop-orders"]);
    assert_eq!(fixture.checkpoint(), "c1");
    assert_eq!(summary.cost_usd, 7.0);
}

#[tokio::test]
async fn a_second_build_without_changes_never_calls_the_model() {
    let fixture = Fixture::first_commit();
    fixture.build().await.unwrap();
    fixture.model.extracted();

    let summary = fixture.build().await.unwrap();

    assert_eq!((summary.unchanged, summary.built.len(), summary.cost_usd), (3, 0, 0.0));
    assert!(fixture.model.extracted().is_empty());
    assert_eq!(fixture.model.splits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_later_build_starts_from_the_checkpoint() {
    let fixture = Fixture::first_commit();
    fixture.build().await.unwrap();
    fixture.model.extracted();
    fixture.codebase.commit("c2", &[("login.go", "login v2"), ("db.go", "db"), ("health.go", "health")]);

    let summary = fixture.build().await.unwrap();

    assert_eq!(fixture.model.extracted(), ["login.go", "health.go"]);
    assert_eq!(fixture.model.splits.lock().unwrap()[1], ["health.go"]);
    assert_eq!(summary.removed, ["shop-orders"]);
    assert_eq!(fixture.store.case_ids(), ["shop-db", "shop-health", "shop-login"]);
    assert_eq!(fixture.checkpoint(), "c2");
}

#[tokio::test]
async fn a_stopped_build_continues_with_the_parts_that_are_left() {
    let fixture = Fixture::first_commit();
    *fixture.model.fail_on.lock().unwrap() = Some("orders.go".into());
    assert!(fixture.build().await.is_err());
    assert_eq!(fixture.model.extracted(), ["db.go", "login.go"]);
    *fixture.model.fail_on.lock().unwrap() = None;

    let summary = fixture.build().await.unwrap();

    assert_eq!(fixture.model.extracted(), ["orders.go"]);
    assert_eq!((summary.built.len(), summary.unchanged), (1, 2));
}

#[tokio::test]
async fn a_case_edited_by_hand_is_never_overwritten_or_removed() {
    let fixture = Fixture::first_commit();
    fixture.build().await.unwrap();
    fixture.model.extracted();
    fixture.store.edit("shop-login");
    fixture.store.edit("shop-orders");
    fixture.codebase.commit("c2", &[("login.go", "login v2"), ("db.go", "db")]);

    let summary = fixture.build().await.unwrap();

    assert_eq!(summary.kept_edited, ["shop-orders", "shop-login"]);
    assert!(fixture.model.extracted().is_empty());
    assert_eq!(fixture.store.case_hash("shop-login").unwrap().as_deref(), Some("edited"));
}

#[tokio::test]
async fn a_lost_checkpoint_builds_again_from_the_start() {
    let fixture = Fixture::first_commit();
    fixture.build().await.unwrap();
    fixture.codebase.commit("c2", &[("login.go", "login v2")]);
    fixture.codebase.forget("c1");

    let plan = fixture.use_case().plan(&options()).await.unwrap();
    let summary = fixture.build().await.unwrap();

    assert!(plan.checkpoint_lost);
    assert_eq!(summary.built, ["shop-login"]);
    assert_eq!(fixture.store.case_ids(), ["shop-login"]);
}

#[tokio::test]
async fn labels_that_the_second_reader_doubts_make_no_case() {
    let model = Arc::new(FakeModel { doubtful: true, ..FakeModel::default() });
    let fixture = Fixture { model, ..Fixture::first_commit() };

    let summary = fixture.build().await.unwrap();

    assert_eq!(summary.without_criteria.len(), 3);
    assert!(fixture.store.case_ids().is_empty());
}

#[tokio::test]
async fn a_plan_writes_nothing_and_calls_no_model() {
    let fixture = Fixture::first_commit();

    let plan = fixture.use_case().plan(&options()).await.unwrap();

    assert_eq!((plan.source_files, plan.new_files.len(), plan.checkpoint), (3, 3, None));
    assert!(fixture.store.load().unwrap().is_none());
    assert!(fixture.model.splits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn files_over_the_section_limit_are_reported_and_not_asked_about_again() {
    let fixture = Fixture::first_commit();
    let options = BuildOptions { max_sections: 1, ..options() };

    let first = fixture.use_case().execute(&options, &Quiet).await.unwrap();
    let second = fixture.use_case().execute(&options, &Quiet).await.unwrap();

    assert_eq!(first.unassigned, ["login.go", "orders.go"]);
    assert_eq!((second.unassigned.len(), second.cost_usd), (2, 0.0));
}

#[tokio::test]
async fn another_repository_with_the_same_name_is_refused() {
    let fixture = Fixture::first_commit();
    fixture.build().await.unwrap();
    let other = BuildOptions { repo_path: "/elsewhere/shop".into(), ..options() };

    let result = fixture.use_case().execute(&other, &Quiet).await;

    assert!(matches!(result, Err(EvalError::InvalidInput(m)) if m.contains(REPO)));
}

#[tokio::test]
async fn a_higher_limit_gives_unassigned_files_another_chance() {
    let fixture = Fixture::first_commit();
    let one = BuildOptions { max_sections: 1, ..options() };
    fixture.use_case().execute(&one, &Quiet).await.unwrap();
    fixture.model.extracted();

    let summary = fixture.build().await.unwrap();

    assert_eq!(fixture.model.extracted(), ["login.go", "orders.go"]);
    assert_eq!((summary.unchanged, summary.unassigned.len()), (1, 0));
}

fn big_part() -> Fixture {
    let model = Arc::new(FakeModel { one_part: true, ..FakeModel::default() });
    let fixture = Fixture { model, ..Fixture::default() };
    let half = "x".repeat(MAX_SECTION_BYTES / 2 + 1);
    fixture.codebase.commit("c1", &[("a.go", &half), ("b.go", &half), ("empty.go", "")]);
    fixture
}

#[tokio::test]
async fn a_part_that_is_too_big_is_continued_in_another_part() {
    let fixture = big_part();

    let summary = fixture.build().await.unwrap();

    assert_eq!(summary.built, ["shop-all", "shop-all-2"]);
    assert_eq!(fixture.model.extracted(), ["a.go", "b.go"]);
    assert_eq!(summary.unassigned, ["empty.go"]);
}

#[tokio::test]
async fn files_that_were_not_read_are_reported_when_no_part_is_left() {
    let fixture = big_part();
    let options = BuildOptions { max_sections: 1, ..options() };

    let summary = fixture.use_case().execute(&options, &Quiet).await.unwrap();

    assert_eq!(summary.built, ["shop-all"]);
    assert_eq!(summary.unassigned, ["empty.go", "b.go"]);
    assert_eq!(fixture.store.load().unwrap().unwrap().sections[0].files, ["a.go"]);
}

#[tokio::test]
async fn a_not_met_label_needs_a_last_check_that_finds_nothing() {
    let model = Arc::new(FakeModel {
        one_part: true,
        gaps: vec!["gap real", "gap guarded", "gap unsure"],
        ..FakeModel::default()
    });
    let fixture = Fixture { model, ..Fixture::default() };
    fixture.codebase.commit("c1", &[("login.go", "login")]);

    let summary = fixture.build().await.unwrap();

    assert_eq!(*fixture.model.refute_asked.lock().unwrap(), ["gap real", "gap guarded", "gap unsure"]);
    assert_eq!(*fixture.store.criteria.lock().unwrap(), ["works login.go", "gap real"]);
    assert_eq!(summary.refuted, ["gap guarded", "gap unsure"]);
    assert_eq!(summary.cost_usd, 4.0);
}

#[tokio::test]
async fn without_not_met_labels_there_is_no_last_check() {
    let fixture = Fixture::first_commit();

    fixture.build().await.unwrap();

    assert!(fixture.model.refute_asked.lock().unwrap().is_empty());
}

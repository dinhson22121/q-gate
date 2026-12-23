use std::collections::BTreeSet;
use std::time::Duration;

use crate::domain::classify::{RawRun, RunClass, classify};
use crate::domain::language::TestLanguage;
use crate::domain::profile::TestTarget;
use crate::domain::proof::{
    Proof, cited_line, crash_variant, logic_variants, noticed, pad_to_unique_size, reached, was_interrupted,
};
use qgate_review::application::EvidenceRef;

use super::ports::{TestRunner, Workspace};

const MAX_PROBED_LINES: usize = 2;

pub(super) struct ProofCheck<'a, W, R> {
    pub(super) workspace: &'a W,
    pub(super) runner: &'a R,
    pub(super) target: &'a TestTarget,
    pub(super) timeout: Duration,
}

struct Probe {
    file: String,
    line: usize,
    original: String,
    crash: String,
}

enum Logic {
    Proven,
    Survived,
    Unusable,
    Interrupted,
    Failed,
}

impl<W: Workspace, R: TestRunner> ProofCheck<'_, W, R> {
    pub(super) async fn check(&self, cited: &[EvidenceRef]) -> Proof {
        if cited.is_empty() {
            return Proof::NothingCited;
        }
        let mut used = BTreeSet::new();
        let mut reached_any = false;
        let mut result_checked = false;
        let mut interrupted = false;
        let mut unreached = Vec::new();
        for probe in self.probes(cited) {
            used.insert(probe.original.len());
            let Some((class, raw)) = self.run_edited(&probe.file, &probe.original, probe.crash, &mut used).await else {
                return Proof::Interrupted;
            };
            match reached(class, &raw) {
                Some(true) => {
                    reached_any = true;
                    match self.test_logic(&probe.file, &probe.original, probe.line, &mut used).await {
                        Logic::Proven => return Proof::Proven,
                        Logic::Survived => result_checked = true,
                        Logic::Unusable => {}
                        Logic::Interrupted => interrupted = true,
                        Logic::Failed => return Proof::Interrupted,
                    }
                }
                other => {
                    interrupted |= was_interrupted(class);
                    unreached.push(other);
                }
            }
        }
        let unproven = if interrupted { Proof::Interrupted } else { Proof::NotCheckable };
        if reached_any {
            return if result_checked { Proof::ResultUnchecked } else { unproven };
        }
        if !unreached.is_empty() && unreached.iter().all(|reach| *reach == Some(false)) {
            Proof::NeverReached
        } else {
            unproven
        }
    }

    fn probes(&self, cited: &[EvidenceRef]) -> Vec<Probe> {
        let language = self.target.language;
        cited
            .iter()
            .filter(|reference| TestLanguage::of_path(&reference.file) == Some(language))
            .filter_map(|reference| {
                let original = self.workspace.read_text(&reference.file).ok()?;
                let line = cited_line(&original, reference)?;
                let crash = crash_variant(language, &original, line)?;
                Some(Probe { file: reference.file.clone(), line, original, crash })
            })
            .take(MAX_PROBED_LINES)
            .collect()
    }

    async fn test_logic(&self, file: &str, original: &str, line: usize, used: &mut BTreeSet<usize>) -> Logic {
        let mut survived = false;
        let mut interrupted = false;
        for variant in logic_variants(self.target.language, original, line) {
            let Some((class, _)) = self.run_edited(file, original, variant, used).await else {
                return Logic::Failed;
            };
            match noticed(class) {
                Some(true) => return Logic::Proven,
                Some(false) => survived = true,
                None => interrupted |= was_interrupted(class),
            }
        }
        match (survived, interrupted) {
            (true, _) => Logic::Survived,
            (false, true) => Logic::Interrupted,
            (false, false) => Logic::Unusable,
        }
    }

    async fn run_edited(
        &self,
        file: &str,
        original: &str,
        edited: String,
        used: &mut BTreeSet<usize>,
    ) -> Option<(RunClass, RawRun)> {
        let edited = pad_to_unique_size(edited, used);
        if self.workspace.write_file(file, &edited, false).is_err() {
            let _ = self.workspace.write_file(file, original, false);
            return None;
        }
        let cwd = self.workspace.root().join(&self.target.module_dir);
        let raw = self.runner.run(&cwd, &self.target.command, self.timeout).await;
        self.workspace.write_file(file, original, false).ok()?;
        Some((classify(self.target.language, &raw), raw))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::application::fakes::{FakeRunner, GO_ASSERTION_OUTPUT, GO_BUILD_OUTPUT, failed_run};
    use crate::infrastructure::SnapshotWorkspace;

    const CALC: &str = "package calc\n\nfunc Add(a, b int) int {\n\treturn a - b\n}\n";
    const CRASH_REACHED: &str = "panic: qgate-reached";

    fn target() -> TestTarget {
        TestTarget {
            language: TestLanguage::Go,
            module_dir: "calc".into(),
            test_file: "calc/qgate_s1_test.go".into(),
            command: vec!["go".into(), "test".into(), "./calc".into()],
        }
    }

    fn reference(file: &str, line: u32) -> EvidenceRef {
        EvidenceRef { file: file.into(), line, quote: "return a - b".into() }
    }

    fn passing() -> RawRun {
        RawRun { exit_code: Some(0), output: "ok".into(), ..RawRun::default() }
    }

    /// Returns the proof, how many runs qgate made, and whether the production file is byte-identical afterwards.
    async fn check_with(runs: Vec<RawRun>, cited: &[EvidenceRef]) -> (Proof, usize, bool) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("calc")).unwrap();
        fs::write(dir.path().join("calc/calc.go"), CALC).unwrap();
        let workspace = SnapshotWorkspace::open(dir.path()).unwrap();
        let runner = FakeRunner::with(runs);
        let target = target();
        let check =
            ProofCheck { workspace: &workspace, runner: &runner, target: &target, timeout: Duration::from_secs(5) };
        let proof = check.check(cited).await;
        let after = fs::read_to_string(dir.path().join("calc/calc.go")).unwrap();
        (proof, runner.calls().len(), after == CALC)
    }

    #[tokio::test]
    async fn nothing_cited_runs_nothing() {
        assert_eq!(check_with(vec![], &[]).await, (Proof::NothingCited, 0, true));
    }

    #[tokio::test]
    async fn a_test_that_reaches_the_crash_and_notices_the_inverted_logic_is_proven() {
        let runs = vec![failed_run(CRASH_REACHED), failed_run(GO_ASSERTION_OUTPUT)];
        let cited = [reference("calc/calc.go", 4)];
        assert_eq!(check_with(runs, &cited).await, (Proof::Proven, 2, true));
    }

    #[tokio::test]
    async fn a_test_that_never_reaches_the_cited_line_is_not_proven() {
        let cited = [reference("calc/calc.go", 4)];
        assert_eq!(check_with(vec![passing()], &cited).await, (Proof::NeverReached, 1, true));
    }

    #[tokio::test]
    async fn a_test_that_reaches_the_line_but_ignores_the_inverted_logic_is_unchecked() {
        let runs = vec![failed_run(CRASH_REACHED), passing()];
        let cited = [reference("calc/calc.go", 4)];
        assert_eq!(check_with(runs, &cited).await, (Proof::ResultUnchecked, 2, true));
    }

    #[tokio::test]
    async fn an_inverted_run_that_does_not_compile_is_not_checkable() {
        let runs = vec![failed_run(CRASH_REACHED), failed_run("undefined: x")];
        let cited = [reference("calc/calc.go", 4)];
        assert_eq!(check_with(runs, &cited).await, (Proof::NotCheckable, 2, true));
    }

    #[tokio::test]
    async fn a_crash_that_does_not_compile_is_not_checkable() {
        let cited = [reference("calc/calc.go", 4)];
        assert_eq!(check_with(vec![failed_run(GO_BUILD_OUTPUT)], &cited).await, (Proof::NotCheckable, 1, true));
    }

    #[tokio::test]
    async fn a_check_that_times_out_or_cannot_start_is_interrupted() {
        let cited = [reference("calc/calc.go", 4)];
        let timed_out = || RawRun { timed_out: true, ..RawRun::default() };
        let not_started = RawRun { spawn_error: Some("Permission denied".into()), ..RawRun::default() };
        assert_eq!(check_with(vec![timed_out()], &cited).await, (Proof::Interrupted, 1, true));
        assert_eq!(check_with(vec![not_started], &cited).await, (Proof::Interrupted, 1, true));
        let logic_timed_out = vec![failed_run(CRASH_REACHED), timed_out()];
        assert_eq!(check_with(logic_timed_out, &cited).await, (Proof::Interrupted, 2, true));
    }

    #[tokio::test]
    async fn cited_lines_that_cannot_be_probed_are_not_checkable() {
        assert_eq!(check_with(vec![], &[reference("calc/README.md", 4)]).await, (Proof::NotCheckable, 0, true));
        assert_eq!(check_with(vec![], &[reference("calc/calc.go", 40)]).await, (Proof::NotCheckable, 0, true));
    }

    #[tokio::test]
    async fn at_most_two_cited_lines_are_probed() {
        let cited = [reference("calc/calc.go", 4), reference("calc/calc.go", 4), reference("calc/calc.go", 4)];
        assert_eq!(check_with(vec![passing(), passing(), passing()], &cited).await, (Proof::NeverReached, 2, true));
    }
}

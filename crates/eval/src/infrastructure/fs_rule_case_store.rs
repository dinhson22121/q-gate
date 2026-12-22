use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::fs_cases::FsCaseRepository;
use crate::application::{CaseRepository, EvalError, LearnedCaseStore, NewCase};
use crate::domain::case::validate_case_id;
use crate::domain::eval_base::slug;
use crate::domain::rule_case::LearnedCases;

pub const RULE_CASES_DIR: &str = "rule-cases";
const LEARNED_FILE: &str = "learned.json";
const LOCK_FILE: &str = ".learn.lock";

pub struct FsRuleCaseStore {
    root: PathBuf,
}

impl FsRuleCaseStore {
    pub fn new(bases_dir: &Path, repo_name: &str) -> Self {
        Self { root: bases_dir.join(slug(repo_name)) }
    }

    pub fn cases_dir(&self) -> PathBuf {
        self.root.join(RULE_CASES_DIR)
    }
}

fn storage(action: &str, path: &Path, error: impl std::fmt::Display) -> EvalError {
    EvalError::Storage(format!("cannot {action} {}: {error}", path.display()))
}

impl LearnedCaseStore for FsRuleCaseStore {
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError> {
        fs::create_dir_all(&self.root).map_err(|e| storage("create", &self.root, e))?;
        let path = self.root.join(LOCK_FILE);
        let file = File::create(&path).map_err(|e| storage("create", &path, e))?;
        file.try_lock().map_err(|_| EvalError::Busy("qgate is already learning from this repository".into()))?;
        Ok(Box::new(file))
    }

    fn load(&self) -> Result<Option<LearnedCases>, EvalError> {
        let path = self.root.join(LEARNED_FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| storage("understand", &path, e)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage("read", &path, e)),
        }
    }

    fn save(&self, learned: &LearnedCases) -> Result<(), EvalError> {
        fs::create_dir_all(&self.root).map_err(|e| storage("create", &self.root, e))?;
        let path = self.root.join(LEARNED_FILE);
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(learned).map_err(|e| storage("encode", &path, e))?;
        fs::write(&temporary, bytes).map_err(|e| storage("write", &temporary, e))?;
        fs::rename(&temporary, &path).map_err(|e| storage("replace", &path, e))
    }

    fn put_case(&self, case: &NewCase) -> Result<(), EvalError> {
        self.remove_case(&case.case.id)?;
        FsCaseRepository::new(self.cases_dir()).write(case)
    }

    fn remove_case(&self, case_id: &str) -> Result<(), EvalError> {
        validate_case_id(case_id)?;
        let dir = self.cases_dir().join(case_id);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(storage("remove", &dir, e)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::BaseFile;
    use crate::domain::case::parse_case;

    fn new_case(patch: &str) -> NewCase {
        let text = "id = \"shop-rule-a\"\nlanguage = \"rust\"\n[rule]\nscope = \"global\"\ntitle = \"A\"\n\
                    [[expected]]\nfile = \"a.rs\"\nline = 1\ncategory = \"architecture\"\n";
        NewCase {
            case: parse_case(text).unwrap(),
            base_files: vec![BaseFile { path: "b.rs".into(), bytes: b"b\n".to_vec() }],
            patch: patch.into(),
        }
    }

    #[test]
    fn cases_are_replaced_loaded_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsRuleCaseStore::new(dir.path(), "Shop");
        store.put_case(&new_case("one")).unwrap();
        store.put_case(&new_case("two")).unwrap();

        let cases = FsCaseRepository::new(store.cases_dir());
        assert_eq!(cases.load("shop-rule-a").unwrap().patch, "two");
        store.remove_case("shop-rule-a").unwrap();
        store.remove_case("shop-rule-a").unwrap();
        assert!(cases.ids().unwrap().is_empty());
        assert!(store.remove_case("../x").is_err());
    }

    #[test]
    fn the_result_round_trips_and_only_one_build_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsRuleCaseStore::new(dir.path(), "Shop");
        assert_eq!(store.load().unwrap(), None);
        let learned = LearnedCases { repo_path: "/repos/shop".into(), ..LearnedCases::default() };
        store.save(&learned).unwrap();
        assert_eq!(store.load().unwrap(), Some(learned));

        let lock = store.lock().unwrap();
        assert!(matches!(store.lock(), Err(EvalError::Busy(_))));
        drop(lock);
        assert!(store.lock().is_ok());
    }
}

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::fs_cases::{FsCaseRepository, hash_case_dir};
use crate::application::{BaseStore, CaseRepository, EvalError, NewCase};
use crate::domain::case::validate_case_id;
use crate::domain::eval_base::{EvalBase, slug};

const CASES_DIR: &str = "cases";
const STAGING_DIR: &str = ".staging";
const CHECKPOINT_FILE: &str = "checkpoint.json";
const LOCK_FILE: &str = ".build.lock";

/// One folder per repository: `checkpoint.json` and case folders in the `eval/cases` format.
pub struct FsBaseStore {
    root: PathBuf,
}

impl FsBaseStore {
    pub fn new(bases_dir: &Path, repo_name: &str) -> Self {
        Self { root: bases_dir.join(slug(repo_name)) }
    }

    pub fn cases_dir(&self) -> PathBuf {
        self.root.join(CASES_DIR)
    }

    fn case_dir(&self, id: &str) -> Result<PathBuf, EvalError> {
        validate_case_id(id)?;
        Ok(self.cases_dir().join(id))
    }
}

fn storage(action: &str, path: &Path, error: impl std::fmt::Display) -> EvalError {
    EvalError::Storage(format!("cannot {action} {}: {error}", path.display()))
}

fn remove_dir(path: &Path) -> Result<(), EvalError> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(storage("remove", path, e)),
        _ => Ok(()),
    }
}

struct BuildLock(File);

impl Drop for BuildLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl BaseStore for FsBaseStore {
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError> {
        fs::create_dir_all(&self.root).map_err(|e| storage("create", &self.root, e))?;
        let path = self.root.join(LOCK_FILE);
        let file = File::create(&path).map_err(|e| storage("create", &path, e))?;
        file.try_lock()
            .map_err(|_| EvalError::Busy("an eval base build is already running for this project".into()))?;
        Ok(Box::new(BuildLock(file)))
    }

    fn load(&self) -> Result<Option<EvalBase>, EvalError> {
        let path = self.root.join(CHECKPOINT_FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| storage("understand", &path, e)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage("read", &path, e)),
        }
    }

    fn save(&self, base: &EvalBase) -> Result<(), EvalError> {
        fs::create_dir_all(&self.root).map_err(|e| storage("create", &self.root, e))?;
        let path = self.root.join(CHECKPOINT_FILE);
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(base).map_err(|e| storage("encode", &path, e))?;
        fs::write(&temporary, bytes).map_err(|e| storage("write", &temporary, e))?;
        fs::rename(&temporary, &path).map_err(|e| storage("replace", &path, e))
    }

    fn case_hash(&self, case_id: &str) -> Result<Option<String>, EvalError> {
        let dir = self.case_dir(case_id)?;
        if dir.is_dir() { hash_case_dir(&dir).map(Some) } else { Ok(None) }
    }

    fn put_case(&self, case: &NewCase) -> Result<String, EvalError> {
        let target = self.case_dir(&case.case.id)?;
        let staging = self.root.join(STAGING_DIR);
        remove_dir(&staging)?;
        FsCaseRepository::new(&staging).write(case)?;
        remove_dir(&target)?;
        fs::create_dir_all(self.cases_dir()).map_err(|e| storage("create", &self.cases_dir(), e))?;
        fs::rename(staging.join(&case.case.id), &target).map_err(|e| storage("replace", &target, e))?;
        remove_dir(&staging)?;
        hash_case_dir(&target)
    }

    fn remove_case(&self, case_id: &str) -> Result<(), EvalError> {
        remove_dir(&self.case_dir(case_id)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{BaseFile, CaseWorkspace};
    use crate::domain::case::ExpectedStatus;
    use crate::domain::eval_base::{CodeFile, DraftCriterion, Section, SectionState, patch_adding, section_case};
    use crate::infrastructure::GitWorkspace;

    fn section() -> Section {
        Section {
            id: "login".into(),
            title: "Login".into(),
            files: vec!["app/login.go".into()],
            context: vec!["app/db.go".into()],
            state: SectionState::Built,
            case_hash: None,
        }
    }

    fn new_case(content: &str) -> NewCase {
        let criterion = DraftCriterion {
            text: "Login checks the password".into(),
            expect: ExpectedStatus::Met,
            file: "app/login.go".into(),
            quote: "check()".into(),
        };
        NewCase {
            case: section_case("Shop", "abc", &section(), vec![criterion]),
            base_files: vec![BaseFile { path: "app/db.go".into(), bytes: b"package app\n".to_vec() }],
            patch: patch_adding(&[CodeFile { path: "app/login.go".into(), content: content.into() }]),
        }
    }

    #[tokio::test]
    async fn a_stored_case_can_be_run_by_the_eval() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBaseStore::new(dir.path(), "Shop");
        store.put_case(&new_case("package app\ncheck()")).unwrap();

        let loaded = FsCaseRepository::new(store.cases_dir()).load("shop-login").unwrap();
        let repo = GitWorkspace.materialize(&loaded).await.unwrap();

        assert_eq!(fs::read_to_string(repo.root.join("app/login.go")).unwrap(), "package app\ncheck()");
        assert!(repo.root.join("app/db.go").is_file());
    }

    #[test]
    fn replacing_a_case_changes_its_hash_and_leaves_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBaseStore::new(dir.path(), "Shop");

        let first = store.put_case(&new_case("one\n")).unwrap();
        let second = store.put_case(&new_case("two\n")).unwrap();

        assert_ne!(first, second);
        assert_eq!(store.case_hash("shop-login").unwrap(), Some(second));
        assert_eq!(FsCaseRepository::new(store.cases_dir()).ids().unwrap(), ["shop-login"]);
        store.remove_case("shop-login").unwrap();
        store.remove_case("shop-login").unwrap();
        assert_eq!(store.case_hash("shop-login").unwrap(), None);
    }

    #[test]
    fn the_checkpoint_round_trips_per_repository() {
        let dir = tempfile::tempdir().unwrap();
        let base = EvalBase {
            repo_name: "Shop".into(),
            repo_path: "/repos/shop".into(),
            commit: "abc".into(),
            built_at: chrono::DateTime::UNIX_EPOCH,
            sections: vec![section()],
            unassigned: vec!["x.go".into()],
            max_sections: 12,
        };

        FsBaseStore::new(dir.path(), "Shop").save(&base).unwrap();

        assert_eq!(FsBaseStore::new(dir.path(), "Shop").load().unwrap(), Some(base));
        assert_eq!(FsBaseStore::new(dir.path(), "other").load().unwrap(), None);
    }

    #[test]
    fn only_one_build_can_hold_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBaseStore::new(dir.path(), "Shop");

        let held = store.lock().unwrap();
        assert!(matches!(store.lock(), Err(EvalError::Busy(_))));
        drop(held);

        assert!(store.lock().is_ok());
    }

    #[test]
    fn a_copy_of_the_lock_file_in_another_process_does_not_keep_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCK_FILE);
        let file = File::create(&path).unwrap();
        let _inherited = file.try_clone().unwrap();
        file.try_lock().unwrap();

        drop(BuildLock(file));

        assert!(File::open(&path).unwrap().try_lock().is_ok());
    }
}

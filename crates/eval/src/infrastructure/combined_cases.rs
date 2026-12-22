use std::collections::BTreeSet;

use crate::application::{CaseRepository, EvalError, LoadedCase, NewCase};

#[derive(Default)]
pub struct CombinedCases {
    sources: Vec<Box<dyn CaseRepository>>,
    left_out: BTreeSet<String>,
}

impl CombinedCases {
    pub fn with(mut self, source: impl CaseRepository + 'static) -> Self {
        self.sources.push(Box::new(source));
        self
    }

    pub fn leaving_out(mut self, case_ids: impl IntoIterator<Item = String>) -> Self {
        self.left_out.extend(case_ids);
        self
    }
}

impl CaseRepository for CombinedCases {
    fn ids(&self) -> Result<Vec<String>, EvalError> {
        let mut ids = BTreeSet::new();
        for source in &self.sources {
            ids.extend(source.ids()?);
        }
        Ok(ids.into_iter().filter(|id| !self.left_out.contains(id)).collect())
    }

    fn load(&self, id: &str) -> Result<LoadedCase, EvalError> {
        for source in &self.sources {
            match source.load(id) {
                Err(EvalError::NotFound(_)) => {}
                found => return found,
            }
        }
        Err(EvalError::NotFound(format!("case '{id}' does not exist")))
    }

    fn write(&self, _case: &NewCase) -> Result<(), EvalError> {
        Err(EvalError::InvalidInput("a combined set of cases is read-only".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::BaseFile;
    use crate::domain::case::parse_case;
    use crate::infrastructure::FsCaseRepository;

    fn new_case(id: &str) -> NewCase {
        let text = format!(
            "id = \"{id}\"\nlanguage = \"rust\"\n[[expected]]\nfile = \"a.rs\"\nline = 1\ncategory = \"security\"\n"
        );
        NewCase {
            case: parse_case(&text).unwrap(),
            base_files: vec![BaseFile { path: "b.rs".into(), bytes: b"b\n".to_vec() }],
            patch: "p".into(),
        }
    }

    #[test]
    fn cases_of_every_source_are_listed_and_loaded_except_those_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let source = |name: &str| FsCaseRepository::new(dir.path().join(name));
        source("one").write(&new_case("a")).unwrap();
        source("two").write(&new_case("b")).unwrap();
        source("two").write(&new_case("c")).unwrap();

        let cases = CombinedCases::default().with(source("one")).with(source("two")).leaving_out(["c".to_string()]);

        assert_eq!(cases.ids().unwrap(), ["a", "b"]);
        assert_eq!(cases.load("b").unwrap().case.id, "b");
        assert!(matches!(cases.load("d"), Err(EvalError::NotFound(_))));
        assert!(cases.write(&new_case("d")).is_err());
    }
}

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use super::ports::{BaseFile, EvalError, NewCase};
use crate::domain::eval_base::{
    CodeChanges, CodeFile, DraftCriterion, EvalBase, Judgment, MAX_SECTION_BYTES, Section, SectionDraft, SectionState,
    apply_changes, case_id, confirmed, grounded, is_base_source, patch_adding, place_files, section_case,
};

pub struct Costed<T> {
    pub value: T,
    pub cost_usd: f64,
}

pub trait Codebase: Send + Sync {
    /// Newest commit of the base branch, preferring the remote-tracking branch.
    fn tip<'a>(&'a self, repo: &'a Path, base_branch: &'a str) -> BoxFuture<'a, Result<String, EvalError>>;
    fn paths<'a>(&'a self, repo: &'a Path, commit: &'a str) -> BoxFuture<'a, Result<Vec<String>, EvalError>>;
    /// Text files only; binary and oversized files are left out.
    fn read<'a>(
        &'a self,
        repo: &'a Path,
        commit: &'a str,
        paths: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<CodeFile>, EvalError>>;
    /// `None` when the checkpoint commit is no longer in the repository.
    fn changes<'a>(
        &'a self,
        repo: &'a Path,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<Option<CodeChanges>, EvalError>>;
}

pub struct SplitRequest<'a> {
    pub repo_name: &'a str,
    pub existing: &'a [Section],
    pub files: &'a [CodeFile],
    pub max_sections: usize,
}

pub struct SectionCode<'a> {
    pub title: &'a str,
    pub files: &'a [CodeFile],
    pub context: &'a [CodeFile],
}

pub trait BaseModel: Send + Sync {
    fn split<'a>(
        &'a self,
        request: &'a SplitRequest<'a>,
    ) -> BoxFuture<'a, Result<Costed<Vec<SectionDraft>>, EvalError>>;
    fn extract<'a>(
        &'a self,
        code: &'a SectionCode<'a>,
    ) -> BoxFuture<'a, Result<Costed<Vec<DraftCriterion>>, EvalError>>;
    /// Judges the criteria in order, without being told the expected answers.
    fn judge<'a>(
        &'a self,
        code: &'a SectionCode<'a>,
        criteria: &'a [String],
    ) -> BoxFuture<'a, Result<Costed<Vec<Judgment>>, EvalError>>;
}

pub trait BaseStore: Send + Sync {
    /// Keeps other builds of this project out, also in another process, until it is dropped.
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError>;
    fn load(&self) -> Result<Option<EvalBase>, EvalError>;
    fn save(&self, base: &EvalBase) -> Result<(), EvalError>;
    fn case_hash(&self, case_id: &str) -> Result<Option<String>, EvalError>;
    /// Writes the case, replacing an older one, and returns the hash of its folder.
    fn put_case(&self, case: &NewCase) -> Result<String, EvalError>;
    fn remove_case(&self, case_id: &str) -> Result<(), EvalError>;
}

pub trait BuildProgress: Send + Sync {
    fn note(&self, message: &str);
}

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub base_branch: String,
    pub max_sections: usize,
    pub rebuild: bool,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPlan {
    pub commit: String,
    pub checkpoint: Option<String>,
    pub checkpoint_lost: bool,
    pub source_files: usize,
    pub new_files: Vec<String>,
    pub pending: Vec<String>,
    pub removed: usize,
    pub unchanged: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BuildSummary {
    pub commit: String,
    pub built: Vec<String>,
    pub unchanged: usize,
    pub without_criteria: Vec<String>,
    pub kept_edited: Vec<String>,
    pub removed: Vec<String>,
    pub unassigned: Vec<String>,
    pub cost_usd: f64,
}

struct Prepared {
    plan: BuildPlan,
    sections: Vec<Section>,
    removed: Vec<Section>,
    known: BTreeSet<String>,
    to_place: BTreeSet<String>,
    unassigned: Vec<String>,
}

pub struct BuildEvalBase {
    codebase: Arc<dyn Codebase>,
    model: Arc<dyn BaseModel>,
    store: Arc<dyn BaseStore>,
}

impl BuildEvalBase {
    pub fn new(codebase: Arc<dyn Codebase>, model: Arc<dyn BaseModel>, store: Arc<dyn BaseStore>) -> Self {
        Self { codebase, model, store }
    }

    /// What a build would do, without calling the model or writing anything.
    pub async fn plan(&self, options: &BuildOptions) -> Result<BuildPlan, EvalError> {
        Ok(self.prepare(options).await?.plan)
    }

    pub async fn execute(
        &self,
        options: &BuildOptions,
        progress: &dyn BuildProgress,
    ) -> Result<BuildSummary, EvalError> {
        let prepared = self.prepare(options).await?;
        let mut summary = BuildSummary { commit: prepared.plan.commit.clone(), ..BuildSummary::default() };
        if prepared.plan.checkpoint_lost {
            progress.note("the checkpoint commit is no longer in the repository; building again from the start");
        }
        let (sections, unassigned) = self.place(options, &prepared, &mut summary).await?;
        for section in &prepared.removed {
            let id = case_id(&options.repo_name, &section.id);
            if self.is_edited(&id, section)? {
                summary.kept_edited.push(id);
            } else {
                self.store.remove_case(&id)?;
                summary.removed.push(id);
            }
        }
        let mut base = EvalBase {
            repo_name: options.repo_name.clone(),
            repo_path: options.repo_path.display().to_string(),
            commit: prepared.plan.commit,
            built_at: options.now,
            sections,
            unassigned,
        };
        self.store.save(&base)?;
        self.build_pending(options, &mut base, &mut summary, progress).await?;
        summary.unassigned = base.unassigned;
        Ok(summary)
    }

    async fn prepare(&self, options: &BuildOptions) -> Result<Prepared, EvalError> {
        let repo = &options.repo_path;
        let stored = self.store.load()?;
        if let Some(other) = stored.as_ref().filter(|base| Path::new(&base.repo_path) != repo) {
            return Err(EvalError::InvalidInput(format!(
                "the eval base of '{}' belongs to {}, not to {}",
                options.repo_name,
                other.repo_path,
                repo.display()
            )));
        }
        let commit = self.codebase.tip(repo, &options.base_branch).await?;
        let known: BTreeSet<String> =
            self.codebase.paths(repo, &commit).await?.into_iter().filter(|path| is_base_source(path)).collect();
        if known.is_empty() {
            return Err(EvalError::InvalidInput(format!("no source files found in {} at {commit}", repo.display())));
        }
        let checkpoint = stored.as_ref().map(|base| base.commit.clone());
        let changes = match &checkpoint {
            Some(from) if !options.rebuild => self.codebase.changes(repo, from, &commit).await?,
            _ => None,
        };
        let checkpoint_lost = checkpoint.is_some() && !options.rebuild && changes.is_none();
        let (old_sections, old_unassigned) =
            stored.map_or_else(Default::default, |base| (base.sections, base.unassigned));
        let (sections, removed, to_place, unassigned) = match changes {
            Some(changes) => {
                let (kept, removed) = apply_changes(old_sections, &changes);
                let unassigned: Vec<String> = old_unassigned.into_iter().filter(|path| known.contains(path)).collect();
                let placed: BTreeSet<&String> = kept.iter().flat_map(|s| &s.files).chain(&unassigned).collect();
                let to_place = known.iter().filter(|path| !placed.contains(path)).cloned().collect();
                (kept, removed, to_place, unassigned)
            }
            None => (Vec::new(), old_sections, known.clone(), Vec::new()),
        };
        let is_pending = |section: &&Section| section.state == SectionState::Pending;
        let pending: Vec<String> = sections.iter().filter(is_pending).map(|section| section.title.clone()).collect();
        let plan = BuildPlan {
            commit,
            checkpoint,
            checkpoint_lost,
            source_files: known.len(),
            new_files: to_place.iter().cloned().collect(),
            removed: removed.len(),
            unchanged: sections.len() - pending.len(),
            pending,
        };
        Ok(Prepared { plan, sections, removed, known, to_place, unassigned })
    }

    async fn place(
        &self,
        options: &BuildOptions,
        prepared: &Prepared,
        summary: &mut BuildSummary,
    ) -> Result<(Vec<Section>, Vec<String>), EvalError> {
        if prepared.to_place.is_empty() {
            return Ok((prepared.sections.clone(), prepared.unassigned.clone()));
        }
        let paths: Vec<String> = prepared.to_place.iter().cloned().collect();
        let files = self.codebase.read(&options.repo_path, &prepared.plan.commit, &paths).await?;
        let request = SplitRequest {
            repo_name: &options.repo_name,
            existing: &prepared.sections,
            files: &files,
            max_sections: options.max_sections,
        };
        let answer = self.model.split(&request).await?;
        summary.cost_usd += answer.cost_usd;
        let (sections, left) = place_files(
            prepared.sections.clone(),
            answer.value,
            &prepared.to_place,
            &prepared.known,
            options.max_sections,
        );
        if sections.is_empty() {
            return Err(EvalError::Runner("the model did not assign any file to a part of the project".into()));
        }
        Ok((sections, prepared.unassigned.iter().cloned().chain(left).collect()))
    }

    async fn build_pending(
        &self,
        options: &BuildOptions,
        base: &mut EvalBase,
        summary: &mut BuildSummary,
        progress: &dyn BuildProgress,
    ) -> Result<(), EvalError> {
        let total = base.sections.iter().filter(|section| section.state == SectionState::Pending).count();
        summary.unchanged = base.sections.len() - total;
        let mut done = 0;
        for index in 0..base.sections.len() {
            let section = base.sections[index].clone();
            if section.state != SectionState::Pending {
                continue;
            }
            done += 1;
            let id = case_id(&options.repo_name, &section.id);
            if self.is_edited(&id, &section)? {
                progress.note(&format!("[{done}/{total}] {id}: edited by hand, kept as it is"));
                base.sections[index].state = SectionState::Built;
                summary.kept_edited.push(id);
            } else {
                progress.note(&format!("[{done}/{total}] {id}: reading {} file(s)", section.files.len()));
                base.sections[index] = self.build_section(options, &base.commit, section, &id, summary).await?;
            }
            self.store.save(base)?;
        }
        Ok(())
    }

    async fn build_section(
        &self,
        options: &BuildOptions,
        commit: &str,
        section: Section,
        id: &str,
        summary: &mut BuildSummary,
    ) -> Result<Section, EvalError> {
        let files = self.codebase.read(&options.repo_path, commit, &section.files).await?;
        let files = within_budget(files, MAX_SECTION_BYTES);
        let used: usize = files.iter().map(|file| file.content.len()).sum();
        let context = self.codebase.read(&options.repo_path, commit, &section.context).await?;
        let context = within_budget(context, MAX_SECTION_BYTES.saturating_sub(used));
        let code = SectionCode { title: &section.title, files: &files, context: &context };
        let criteria = if files.is_empty() { Vec::new() } else { self.labelled(&code, summary).await? };
        if criteria.is_empty() {
            self.store.remove_case(id)?;
            summary.without_criteria.push(id.to_string());
            return Ok(Section { state: SectionState::NoCriteria, case_hash: None, ..section });
        }
        let case = NewCase {
            case: section_case(&options.repo_name, commit, &section, criteria),
            base_files: context
                .iter()
                .map(|file| BaseFile { path: file.path.clone(), bytes: file.content.clone().into_bytes() })
                .collect(),
            patch: patch_adding(&files),
        };
        let hash = self.store.put_case(&case)?;
        summary.built.push(id.to_string());
        Ok(Section { state: SectionState::Built, case_hash: Some(hash), ..section })
    }

    async fn labelled(
        &self,
        code: &SectionCode<'_>,
        summary: &mut BuildSummary,
    ) -> Result<Vec<DraftCriterion>, EvalError> {
        let extracted = self.model.extract(code).await?;
        summary.cost_usd += extracted.cost_usd;
        let criteria = grounded(extracted.value, code.files);
        if criteria.is_empty() {
            return Ok(criteria);
        }
        let texts: Vec<String> = criteria.iter().map(|criterion| criterion.text.clone()).collect();
        let judged = self.model.judge(code, &texts).await?;
        summary.cost_usd += judged.cost_usd;
        Ok(confirmed(criteria, &judged.value))
    }

    fn is_edited(&self, case_id: &str, section: &Section) -> Result<bool, EvalError> {
        let on_disk = self.store.case_hash(case_id)?;
        Ok(on_disk.is_some() && on_disk != section.case_hash)
    }
}

fn within_budget(files: Vec<CodeFile>, budget: usize) -> Vec<CodeFile> {
    let mut used = 0;
    files
        .into_iter()
        .filter(|file| {
            let fits = used + file.content.len() <= budget;
            if fits {
                used += file.content.len();
            }
            fits && !file.content.is_empty()
        })
        .collect()
}

#[cfg(test)]
#[path = "build_base_tests.rs"]
mod tests;

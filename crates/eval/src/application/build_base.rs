use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use super::ports::{BaseFile, EvalError, NewCase};
use crate::domain::case::ExpectedStatus;
use crate::domain::eval_base::{
    CodeChanges, CodeFile, DraftCriterion, EvalBase, Judgment, MAX_CONTEXT_BYTES, MAX_SECTION_BYTES, Section,
    SectionDraft, SectionState, apply_changes, case_id, confirmed, continued, grounded, is_base_source, patch_adding,
    place_files, section_case, split_at_budget,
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
    /// Looks for code that does meet criteria labelled as not met. Only `NotMet` means that none was found.
    fn refute<'a>(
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
    /// Texts of the criteria labelled as not met that the last check did not accept.
    pub refuted: Vec<String>,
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
            max_sections: options.max_sections,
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
        let more_allowed = stored.as_ref().is_some_and(|base| base.max_sections < options.max_sections);
        let (old_sections, old_unassigned) =
            stored.map_or_else(Default::default, |base| (base.sections, base.unassigned));
        let (sections, removed, to_place, unassigned) = match changes {
            Some(mut changes) => {
                let used = old_sections.iter().flat_map(|section| section.files.iter().chain(&section.context));
                changes.deleted.extend(used.filter(|path| !known.contains(*path)).cloned());
                let (kept, removed) = apply_changes(old_sections, &changes);
                let unassigned: Vec<String> =
                    old_unassigned.into_iter().filter(|path| !more_allowed && known.contains(path)).collect();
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
        let readable: BTreeSet<String> =
            files.iter().filter(|file| !file.content.is_empty()).map(|file| file.path.clone()).collect();
        let unreadable = prepared.to_place.difference(&readable).cloned();
        let unassigned: Vec<String> = prepared.unassigned.iter().cloned().chain(unreadable).collect();
        if readable.is_empty() {
            return Ok((prepared.sections.clone(), unassigned));
        }
        let request = SplitRequest {
            repo_name: &options.repo_name,
            existing: &prepared.sections,
            files: &files,
            max_sections: options.max_sections,
        };
        let answer = self.model.split(&request).await?;
        summary.cost_usd += answer.cost_usd;
        let (sections, left) =
            place_files(prepared.sections.clone(), answer.value, &readable, &prepared.known, options.max_sections);
        if sections.is_empty() {
            return Err(EvalError::Runner("the model did not assign any file to a part of the project".into()));
        }
        Ok((sections, unassigned.into_iter().chain(left).collect()))
    }

    async fn build_pending(
        &self,
        options: &BuildOptions,
        base: &mut EvalBase,
        summary: &mut BuildSummary,
        progress: &dyn BuildProgress,
    ) -> Result<(), EvalError> {
        let pending = |base: &EvalBase| base.sections.iter().filter(|s| s.state == SectionState::Pending).count();
        summary.unchanged = base.sections.len() - pending(base);
        let (mut index, mut done) = (0, 0);
        while index < base.sections.len() {
            let section = base.sections[index].clone();
            if section.state == SectionState::Pending {
                let step = format!("[{}/{}]", done + 1, done + pending(base));
                let id = case_id(&options.repo_name, &section.id);
                if self.is_edited(&id, &section)? {
                    progress.note(&format!("{step} {id}: edited by hand, kept as it is"));
                    base.sections[index].state = SectionState::Built;
                    summary.kept_edited.push(id);
                } else {
                    let files = self.take_readable(options, base, index).await?;
                    progress.note(&format!("{step} {id}: reading {} file(s)", files.len()));
                    let section = base.sections[index].clone();
                    base.sections[index] =
                        self.build_section(options, &base.commit, section, &files, &id, summary).await?;
                }
                done += 1;
                self.store.save(base)?;
            }
            index += 1;
        }
        Ok(())
    }

    /// Reads the files of a part. What does not fit goes to a new part, or is listed as unassigned when no more
    /// parts are allowed, so a part only names files that were really read.
    async fn take_readable(
        &self,
        options: &BuildOptions,
        base: &mut EvalBase,
        index: usize,
    ) -> Result<Vec<CodeFile>, EvalError> {
        let section = base.sections[index].clone();
        let mut files = self.codebase.read(&options.repo_path, &base.commit, &section.files).await?;
        files.retain(|file| !file.content.is_empty());
        let paths = |files: &[CodeFile]| files.iter().map(|file| file.path.clone()).collect::<Vec<_>>();
        let readable = paths(&files);
        base.unassigned.extend(section.files.iter().filter(|path| !readable.contains(path)).cloned());
        let (files, rest) = split_at_budget(files, MAX_SECTION_BYTES);
        base.sections[index].files = paths(&files);
        if !rest.is_empty() {
            if base.sections.len() < options.max_sections {
                let next = continued(&section, paths(&rest), &base.sections);
                base.sections.insert(index + 1, next);
            } else {
                base.unassigned.extend(paths(&rest));
            }
        }
        Ok(files)
    }

    async fn build_section(
        &self,
        options: &BuildOptions,
        commit: &str,
        section: Section,
        files: &[CodeFile],
        id: &str,
        summary: &mut BuildSummary,
    ) -> Result<Section, EvalError> {
        let context = self.codebase.read(&options.repo_path, commit, &section.context).await?;
        let (context, _) = split_at_budget(context, MAX_CONTEXT_BYTES);
        let code = SectionCode { title: &section.title, files, context: &context };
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
            patch: patch_adding(files),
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
        let judged = self.model.judge(code, &texts(&criteria)).await?;
        summary.cost_usd += judged.cost_usd;
        let (not_met, mut kept): (Vec<_>, Vec<_>) = confirmed(criteria, &judged.value)
            .into_iter()
            .partition(|criterion| criterion.expect == ExpectedStatus::NotMet);
        if not_met.is_empty() {
            return Ok(kept);
        }
        let claimed = texts(&not_met);
        let checked = self.model.refute(code, &claimed).await?;
        summary.cost_usd += checked.cost_usd;
        let standing = confirmed(not_met, &checked.value);
        let survives = |text: &String| standing.iter().any(|criterion| criterion.text == *text);
        summary.refuted.extend(claimed.into_iter().filter(|text| !survives(text)));
        kept.extend(standing);
        Ok(kept)
    }

    fn is_edited(&self, case_id: &str, section: &Section) -> Result<bool, EvalError> {
        let on_disk = self.store.case_hash(case_id)?;
        Ok(on_disk.is_some() && on_disk != section.case_hash)
    }
}

fn texts(criteria: &[DraftCriterion]) -> Vec<String> {
    criteria.iter().map(|criterion| criterion.text.clone()).collect()
}

#[cfg(test)]
#[path = "build_base_tests.rs"]
mod tests;

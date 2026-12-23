use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::infrastructure::local_git::{git_output, hardened_git};
use crate::infrastructure::snapshot::{Snapshot, export_commit, neutralised_filters, resolve_commit};

pub async fn export_working_tree(repo: &Path, parent: &Path) -> Result<Snapshot> {
    let head = resolve_commit(repo, "HEAD").await?;
    let snapshot = export_commit(repo, &head, parent).await?;
    let (repo, target) = (repo.to_path_buf(), snapshot.path().to_path_buf());
    let changed = working_tree_changes(&repo).await?;
    tokio::task::spawn_blocking(move || overlay(&repo, &target, &changed)).await??;
    Ok(snapshot)
}

async fn working_tree_changes(repo: &Path) -> Result<Vec<PathBuf>> {
    let filters = neutralised_filters(repo).await?;
    let changed = ["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff", "HEAD", "--"];
    let mut paths = listed_paths(repo, &filters, &changed).await?;
    paths.extend(listed_paths(repo, &filters, &["ls-files", "-z", "--others", "--exclude-standard"]).await?);
    paths.sort();
    paths.dedup();
    Ok(paths)
}

async fn listed_paths(repo: &Path, filters: &[String], args: &[&str]) -> Result<Vec<PathBuf>> {
    let mut command = hardened_git(repo);
    command.args(filters).args(args);
    let output = git_output(command).await.context("failed to run git")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args[0], String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).split('\0').filter(|p| !p.is_empty()).map(PathBuf::from).collect())
}

fn overlay(repo: &Path, target: &Path, paths: &[PathBuf]) -> Result<()> {
    for rel in paths {
        if !is_plain_relative(rel) || has_symlink_ancestor(repo, rel) || has_symlink_ancestor(target, rel) {
            continue;
        }
        let (source, dest) = (repo.join(rel), target.join(rel));
        match std::fs::symlink_metadata(&source) {
            Ok(meta) if meta.is_file() => copy_file(&source, &dest)?,
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => remove_file(&dest)?,
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", source.display())),
        }
    }
    Ok(())
}

fn copy_file(source: &Path, dest: &Path) -> Result<()> {
    remove_file(dest)?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::copy(source, dest).with_context(|| format!("cannot copy {}", source.display()))?;
    Ok(())
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_dir() => {
            std::fs::remove_file(path).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn is_plain_relative(rel: &Path) -> bool {
    rel.components().next().is_some() && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

fn has_symlink_ancestor(root: &Path, rel: &Path) -> bool {
    let mut current = root.to_path_buf();
    let Some(parent) = rel.parent() else { return false };
    for component in parent.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
#[path = "working_tree_snapshot_tests.rs"]
mod tests;

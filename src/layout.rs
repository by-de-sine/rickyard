//! The layout every verb operates on:
//!
//! ```text
//! <root>/<project>/          a project: bare clone + one worktree per task
//!   .bare/                   the object store; its presence makes a project
//!   .git                     "gitdir: ./.bare", so git works at the project dir
//!   main/                    integration worktree, never a task
//!   <slug>/                  one task: worktree, branch == slug
//! ```
//!
//! Project discovery is "a directory under root containing `.bare`". Task
//! discovery is "a worktree directory under a project that is not `main`,
//! `master` or a dot-directory". Reserved names are still reachable when
//! named outright; they are just never listed or inferred.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

/// The integration worktree's directory name, whatever the branch is called.
pub const INTEGRATION_DIR: &str = "main";
/// Never a task, even if someone makes a worktree by that name.
pub const RESERVED: &[&str] = &["main", "master"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub project: Project,
    pub slug: String,
    pub dir: PathBuf,
}

impl Project {
    pub fn at(root: &Path, name: &str) -> Self {
        Project {
            name: name.to_string(),
            dir: root.join(name),
        }
    }

    pub fn bare(&self) -> PathBuf {
        self.dir.join(".bare")
    }

    pub fn main_dir(&self) -> PathBuf {
        self.dir.join(INTEGRATION_DIR)
    }

    pub fn exists(&self) -> bool {
        self.bare().is_dir()
    }

    pub fn task_dir(&self, slug: &str) -> PathBuf {
        self.dir.join(slug)
    }

    /// A task (or `main`) whose worktree exists.
    pub fn task(&self, slug: &str) -> Option<Task> {
        let dir = self.task_dir(slug);
        is_worktree(&dir).then(|| Task {
            project: self.clone(),
            slug: slug.to_string(),
            dir,
        })
    }

    /// Every task worktree, sorted by slug.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut out = Vec::new();
        for name in sorted_dirs(&self.dir)? {
            if name.starts_with('.') || RESERVED.contains(&name.as_str()) {
                continue;
            }
            if let Some(task) = self.task(&name) {
                out.push(task);
            }
        }
        Ok(out)
    }
}

impl Task {
    pub fn label(&self) -> String {
        format!("{}/{}", self.project.name, self.slug)
    }

    pub fn is_integration(&self) -> bool {
        RESERVED.contains(&self.slug.as_str())
    }
}

/// Every project under the root, sorted by name.
pub fn projects(root: &Path) -> Result<Vec<Project>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    Ok(sorted_dirs(root)?
        .into_iter()
        .filter(|n| validate_slug(n).is_ok())
        .map(|n| Project::at(root, &n))
        .filter(Project::exists)
        .collect())
}

/// The project called `name`, if it is laid out under the root.
pub fn project(root: &Path, name: &str) -> Option<Project> {
    validate_slug(name).ok()?;
    let p = Project::at(root, name);
    p.exists().then_some(p)
}

pub fn is_worktree(dir: &Path) -> bool {
    dir.join(".git").exists()
}

fn sorted_dirs(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| anyhow!("reading {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

/// A slug becomes a DNS label, a Compose project name and a directory, so
/// the rule is strict: lowercase letters, digits, single dashes, not at
/// either end. Project names follow the same rule because a preview
/// hostname is `<project>-<slug>`.
pub fn validate_slug(slug: &str) -> Result<()> {
    let chars_ok = slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let ok = !slug.is_empty()
        && chars_ok
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if ok {
        Ok(())
    } else {
        Err(anyhow!(
            "invalid name {slug:?}: use lowercase letters, digits and single dashes, \
             not at either end (it becomes a DNS label, a Compose project name and a directory)"
        ))
    }
}

/// Where the current directory sits in the layout.
#[derive(Debug)]
pub enum Location {
    /// Not under the root at all.
    Outside,
    /// The root itself.
    Root,
    /// Inside a project but not inside one of its worktrees.
    Project(Project),
    /// Inside a worktree (`main` included; check `Task::is_integration`).
    Task(Task),
}

pub fn locate(root: &Path, cwd: &Path) -> Location {
    let (Ok(root_c), Ok(cwd_c)) = (root.canonicalize(), cwd.canonicalize()) else {
        return Location::Outside;
    };
    let Ok(rel) = cwd_c.strip_prefix(&root_c) else {
        return Location::Outside;
    };
    let mut parts = rel.components().filter_map(|c| c.as_os_str().to_str());
    let Some(pname) = parts.next() else {
        return Location::Root;
    };
    let Some(project) = project(root, pname) else {
        return Location::Outside;
    };
    match parts.next().and_then(|t| project.task(t)) {
        Some(task) => Location::Task(task),
        None => Location::Project(project),
    }
}

#[cfg(test)]
mod tests {
    use super::validate_slug;

    #[test]
    fn slugs() {
        for ok in ["a", "fix-login", "404", "a-1-b"] {
            assert!(validate_slug(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-a", "a-", "a--b", "Fix", "a_b", "a.b", "a/b", "é"] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
    }
}

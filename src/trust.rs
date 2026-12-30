//! The trust boundary for project-controlled code, done as direnv does it.
//!
//! Hooks and manifest `run` lines under `.dev/` execute as the user, compose
//! files decide what a container may reach, and a cloned repository is not
//! the user. Each such file needs an approval: a file in `<state>/allow/`
//! named by the SHA-256 of the file's absolute path, a newline, and its
//! contents (direnv's `fileHash`), holding that path. Approvals accumulate,
//! so going back to approved contents asks nothing.
//!
//! An approval is bound to a path, but a file is also approved when the same
//! project approved the same contents at the same name in another of its
//! worktrees, removed since or not. Any worktree of a project can check out
//! any of its branches and stay trusted while those files match, so a new
//! worktree holding them grants nothing a checkout would not. Another
//! project, other contents, or the same contents under another name still
//! ask: a compose file and a hook carry different authority. Inheriting
//! writes nothing; `allow/` holds only what `trust` was asked to approve.
//!
//! A verb that would execute any of it refuses while one file lacks an
//! approval, names those files, and names `rickyard trust`. There is no
//! sandbox. The approval is the boundary.

use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::layout::{self, Task};
use crate::manifest;
use crate::ui::BIN;

/// One file that needs an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// As the user would name it: relative to the worktree.
    pub name: String,
    /// Absolute; part of the hash.
    pub path: PathBuf,
    pub hash: String,
    /// What was hashed, to ask whether another worktree approved it.
    contents: Vec<u8>,
}

/// A file approved only through another worktree of the same project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inherited {
    /// As in [`Item::name`].
    pub name: String,
    /// The worktree whose approval covers it; it may since have been removed.
    pub from: String,
}

pub enum Status {
    /// The worktree has no `.dev/` directory; nothing to trust or refuse.
    NoDev,
    Trusted {
        items: Vec<Item>,
        /// The items approved only through another worktree; empty when
        /// every item has an approval of its own.
        inherited: Vec<Inherited>,
    },
    Untrusted {
        /// Everything that needs an approval, approved already or not.
        items: Vec<Item>,
        /// What lacks one: "never trusted", or a line per file.
        changes: Vec<String>,
    },
}

/// Every file under `.dev/` and every compose file the manifest names, as
/// they are now. A file that does not exist has nothing to approve; the day
/// it appears it has no approval.
pub fn items(worktree: &Path) -> Result<Vec<Item>> {
    let worktree = std::path::absolute(worktree)
        .with_context(|| format!("resolving {}", worktree.display()))?;
    let mut paths = BTreeMap::new();
    let dev = worktree.join(manifest::DIR);
    walk(manifest::DIR, &dev, &mut Vec::new(), &mut paths)?;
    // A manifest that does not parse names no compose files, and no verb
    // gets as far as running any: fixing it changes its hash.
    if let Ok(Some(m)) = manifest::load(&worktree) {
        for file in &m.stack.compose {
            paths.insert(file.clone(), worktree.join(file));
        }
    }
    let mut out = Vec::new();
    for (name, path) in paths {
        if !path.is_file() {
            continue;
        }
        let contents =
            std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let hash = hash(path.as_os_str().as_encoded_bytes(), &contents);
        out.push(Item {
            name,
            path,
            hash,
            contents,
        });
    }
    Ok(out)
}

/// direnv's `fileHash`: the path, a newline, the contents.
fn hash(path: &[u8], contents: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path);
    hasher.update(b"\n");
    hasher.update(contents);
    format!("{:x}", hasher.finalize())
}

/// Collect the files under `dir`, following links. `stack` holds the real
/// directories being walked, to refuse a link cycle.
fn walk(
    prefix: &str,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    let real = dir
        .canonicalize()
        .with_context(|| format!("resolving {}", dir.display()))?;
    if stack.contains(&real) {
        return Err(anyhow!(
            "{} is a symlink cycle; {BIN} will not hash or execute through it",
            dir.display()
        ));
    }
    stack.push(real);
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if path.is_dir() {
            walk(&name, &path, stack, out)?;
        } else {
            out.insert(name, path);
        }
    }
    stack.pop();
    Ok(())
}

fn allow_dir(state: &Path) -> PathBuf {
    state.join("allow")
}

/// The paths that have ever been approved, to tell "modified" from "added".
fn approved_paths(state: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(allow_dir(state)) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(|e| std::fs::read_to_string(e.ok()?.path()).ok())
        .map(|s| s.strip_suffix('\n').unwrap_or(&s).to_string())
        .collect()
}

/// Approve every item; returns the approval directory.
pub fn allow(state: &Path, items: &[Item]) -> Result<PathBuf> {
    let dir = allow_dir(state);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for item in items {
        let file = dir.join(&item.hash);
        std::fs::write(&file, format!("{}\n", item.path.display()))
            .with_context(|| format!("writing {}", file.display()))?;
    }
    Ok(dir)
}

/// Where `path` sits in `project_dir`'s layout: the worktree's slug and the
/// name below it, joined with `/`. `None` outside the layout, and for a
/// name that is not plain (`..`, `.`, a root), which is never inherited.
fn in_project(project_dir: &Path, path: &Path) -> Option<(String, String)> {
    let mut parts = path.strip_prefix(project_dir).ok()?.components();
    let slug = match parts.next()? {
        std::path::Component::Normal(s) => s.to_str()?.to_string(),
        _ => return None,
    };
    layout::validate_slug(&slug).ok()?;
    let mut name = Vec::new();
    for part in parts {
        match part {
            std::path::Component::Normal(s) => name.push(s.to_str()?),
            _ => return None,
        }
    }
    (!name.is_empty()).then(|| (slug, name.join("/")))
}

/// Does everything in the task's worktree that needs an approval have one,
/// of its own or inherited from another worktree of the same project?
pub fn status(state: &Path, task: &Task) -> Result<Status> {
    if manifest::dev_dir(&task.dir).is_none() {
        return Ok(Status::NoDev);
    }
    let items = items(&task.dir)?;
    let dir = allow_dir(state);
    let pending: Vec<&Item> = items
        .iter()
        .filter(|i| !dir.join(&i.hash).is_file())
        .collect();
    if pending.is_empty() {
        return Ok(Status::Trusted {
            items,
            inherited: Vec::new(),
        });
    }
    let known = approved_paths(state);
    // Every approval in this project, by the name it was made under. Items
    // carry the worktree made absolute, so the project directory is too.
    let project_dir = std::path::absolute(&task.project.dir)
        .with_context(|| format!("resolving {}", task.project.dir.display()))?;
    let worktree = std::path::absolute(&task.dir)
        .with_context(|| format!("resolving {}", task.dir.display()))?;
    let mut by_name: BTreeMap<String, Vec<(String, &str)>> = BTreeMap::new();
    for path in &known {
        if let Some((slug, name)) = in_project(&project_dir, Path::new(path)) {
            by_name.entry(name).or_default().push((slug, path));
        }
    }
    let name_of = |i: &Item| {
        in_project(&project_dir, &i.path)
            .filter(|(slug, _)| worktree == project_dir.join(slug))
            .map(|(_, name)| name)
    };
    let mut inherited = Vec::new();
    let mut refused = Vec::new();
    for item in pending {
        // The same bytes approved at the same name in another worktree:
        // its approval is the one this item's contents would have there.
        let from = name_of(item)
            .and_then(|n| by_name.get(&n))
            .into_iter()
            .flatten()
            .find(|(_, path)| dir.join(hash(path.as_bytes(), &item.contents)).is_file());
        match from {
            Some((slug, _)) => inherited.push(Inherited {
                name: item.name.clone(),
                from: slug.clone(),
            }),
            None => refused.push(item),
        }
    }
    if refused.is_empty() {
        return Ok(Status::Trusted { items, inherited });
    }
    // Modified: this path, or this name somewhere in the project, was
    // approved with other contents. Added: neither ever was.
    let seen = |i: &Item| {
        known.contains(&i.path.display().to_string())
            || name_of(i).is_some_and(|n| by_name.contains_key(&n))
    };
    let changes = if by_name.is_empty() && !items.iter().any(seen) {
        vec!["never trusted".to_string()]
    } else {
        refused
            .iter()
            .map(|i| {
                let word = if seen(i) { "modified" } else { "added" };
                format!("{word:<9} {}", i.name)
            })
            .collect()
    };
    Ok(Status::Untrusted { items, changes })
}

/// How `trust` wants to be invoked for this worktree: the project alone
/// means its integration worktree.
pub fn trust_command(task: &Task) -> String {
    if task.is_integration() {
        format!("{BIN} trust {}", task.project.name)
    } else {
        format!("{BIN} trust {} {}", task.project.name, task.slug)
    }
}

/// The refusal every executing verb raises for an untrusted worktree.
pub fn refusal(task: &Task, changes: &[String]) -> anyhow::Error {
    let mut msg = format!(
        ".dev/ in {} is not trusted\n  since the last trust:",
        task.label()
    );
    for change in changes {
        msg.push_str("\n    ");
        msg.push_str(change);
    }
    msg.push_str(&format!(
        "\n  review {} and the compose files it names, then run `{}`",
        task.dir.join(manifest::DIR).display(),
        trust_command(task)
    ));
    anyhow!(msg)
}

#[cfg(test)]
mod tests {
    use super::in_project;
    use std::path::Path;

    fn at(path: &str) -> Option<(String, String)> {
        in_project(Path::new("/r/alpha"), Path::new(path))
    }

    #[test]
    fn an_approval_is_placed_by_worktree_and_name() {
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(at("/r/alpha/t1/.dev/hooks/up"), pair("t1", ".dev/hooks/up"));
        assert_eq!(at("/r/alpha/main/compose.yml"), pair("main", "compose.yml"));
        // a component boundary, not a string prefix
        assert_eq!(at("/r/alpha-2/t1/.dev/hooks/up"), None);
        assert_eq!(at("/r/other/t1/.dev/hooks/up"), None);
        // not a worktree's file
        assert_eq!(at("/r/alpha"), None);
        assert_eq!(at("/r/alpha/t1"), None);
        assert_eq!(at("/r/alpha/.bare/config"), None);
        // a name that steps out of its worktree is never inherited
        assert_eq!(at("/r/alpha/t1/../t2/.dev/x"), None);
        assert_eq!(at("/r/alpha/t1/.dev/../../x"), None);
    }
}

//! The trust boundary for project-controlled code, done as direnv does it.
//!
//! Hooks and manifest `run` lines under `.dev/` execute as the user, compose
//! files decide what a container may reach, and a cloned repository is not
//! the user. Each such file needs an approval: a file in `<state>/allow/`
//! named by the SHA-256 of the file's absolute path, a newline, and its
//! contents (direnv's `fileHash`), holding that path. Approvals accumulate,
//! so going back to approved contents asks nothing, and they are bound to a
//! path, so every worktree is approved on its own. A verb that would execute
//! any of it refuses while one file lacks an approval, names those files, and
//! names `offshoot trust`. There is no sandbox. The approval is the boundary.

use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::layout::Task;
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
}

pub enum Status {
    /// The worktree has no `.dev/` directory; nothing to trust or refuse.
    NoDev,
    Trusted(Vec<Item>),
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
        let hash = hash(&path)?;
        out.push(Item { name, path, hash });
    }
    Ok(out)
}

fn hash(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(b"\n");
    hasher.update(&bytes);
    Ok(format!("{:x}", hasher.finalize()))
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

/// Does everything in `worktree` that needs an approval have one?
pub fn status(state: &Path, worktree: &Path) -> Result<Status> {
    if manifest::dev_dir(worktree).is_none() {
        return Ok(Status::NoDev);
    }
    let items = items(worktree)?;
    let dir = allow_dir(state);
    let pending: Vec<&Item> = items
        .iter()
        .filter(|i| !dir.join(&i.hash).is_file())
        .collect();
    if pending.is_empty() {
        return Ok(Status::Trusted(items));
    }
    let known = approved_paths(state);
    let seen = |i: &Item| known.contains(&i.path.display().to_string());
    let changes = if !items.iter().any(seen) {
        vec!["never trusted".to_string()]
    } else {
        pending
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

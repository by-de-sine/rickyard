//! The trust boundary for project-controlled code.
//!
//! Hooks and manifest `run` lines under `.dev/` execute as the user, and a
//! cloned repository is not the user. So, as direnv and mise do: the first
//! time a project's `.dev/` directory is seen, and whenever its content hash
//! changes afterwards, every verb that would execute it refuses, prints what
//! changed, and names `offshoot trust`, which records the hash in user state.
//! There is no sandbox. The trust record is the boundary.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::layout::Task;
use crate::ui::BIN;

/// What a `.dev/` directory contains: one digest per file, and one over all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub hash: String,
    /// relative path -> `file:x:<sha256>` (or `-` for not executable). A
    /// symlink is `link:` over its target text *and* what it resolves to, and
    /// a symlinked directory is walked, so nothing reached through `.dev/`
    /// can change behind an unchanged hash.
    pub files: BTreeMap<String, String>,
}

/// `<state>/trust/<project>.toml`
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    hash: String,
    trusted_at: u64,
    files: BTreeMap<String, String>,
}

pub enum Status {
    /// The worktree has no `.dev/` directory; nothing to trust or refuse.
    NoDev,
    Trusted(Snapshot),
    Untrusted {
        snapshot: Snapshot,
        /// What differs from the record, or "never trusted".
        changes: Vec<String>,
    },
}

pub fn snapshot(dev_dir: &Path) -> Result<Snapshot> {
    let mut files = BTreeMap::new();
    walk("", dev_dir, &mut Vec::new(), &mut files)?;
    let mut hasher = Sha256::new();
    for (path, digest) in &files {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    Ok(Snapshot {
        hash: format!("sha256:{:x}", hasher.finalize()),
        files,
    })
}

/// `prefix` is `dir`'s path relative to `.dev/` as the project spells it,
/// which for a symlinked directory is not where `dir` really is. `stack`
/// holds the real directories being walked, to refuse a link cycle.
fn walk(
    prefix: &str,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    out: &mut BTreeMap<String, String>,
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
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            walk(&rel, &path, stack, out)?;
            continue;
        }
        if !meta.file_type().is_symlink() {
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let exec = if is_executable(&meta) { "x" } else { "-" };
            out.insert(rel, format!("file:{exec}:{:x}", Sha256::digest(&bytes)));
            continue;
        }
        // A hook runs whatever the link resolves to, so that is what is
        // hashed, along with the link text. A link that resolves to nothing
        // says so in its digest: the day its target appears, the hash changes.
        let mut content = std::fs::read_link(&path)?
            .to_string_lossy()
            .into_owned()
            .into_bytes();
        content.push(0);
        let mut exec = "-";
        match std::fs::metadata(&path) {
            Ok(target) if target.is_dir() => {
                content.extend_from_slice(b"dir");
                walk(&rel, &path, stack, out)?;
            }
            Ok(target) => {
                content.extend(
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
                );
                if is_executable(&target) {
                    exec = "x";
                }
            }
            Err(_) => content.extend_from_slice(b"missing"),
        }
        out.insert(rel, format!("link:{exec}:{:x}", Sha256::digest(&content)));
    }
    stack.pop();
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

fn record_path(state: &Path, project: &str) -> PathBuf {
    state.join("trust").join(format!("{project}.toml"))
}

pub fn load_record(state: &Path, project: &str) -> Result<Option<Snapshot>> {
    let path = record_path(state, project);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let rec: Record =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(Snapshot {
        hash: rec.hash,
        files: rec.files,
    }))
}

/// Write the record; returns where it went.
pub fn record(state: &Path, project: &str, snap: &Snapshot) -> Result<PathBuf> {
    let path = record_path(state, project);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let rec = Record {
        hash: snap.hash.clone(),
        trusted_at: now(),
        files: snap.files.clone(),
    };
    std::fs::write(&path, toml::to_string(&rec)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Compare the `.dev/` in `worktree` against the project's record.
pub fn status(state: &Path, project: &str, worktree: &Path) -> Result<Status> {
    let Some(dev) = crate::manifest::dev_dir(worktree) else {
        return Ok(Status::NoDev);
    };
    let snapshot = snapshot(&dev)?;
    Ok(match load_record(state, project)? {
        Some(old) if old.hash == snapshot.hash => Status::Trusted(snapshot),
        Some(old) => {
            let changes = diff(&old, &snapshot);
            Status::Untrusted { snapshot, changes }
        }
        None => Status::Untrusted {
            snapshot,
            changes: vec!["never trusted".to_string()],
        },
    })
}

pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    for (path, digest) in &new.files {
        match old.files.get(path) {
            None => out.push(format!("added     {path}")),
            Some(o) if o != digest => out.push(format!("modified  {path}")),
            _ => {}
        }
    }
    for path in old.files.keys() {
        if !new.files.contains_key(path) {
            out.push(format!("removed   {path}"));
        }
    }
    if out.is_empty() {
        out.push("content hash differs".to_string());
    }
    out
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

/// The refusal every executing verb raises for an untrusted `.dev/`.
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
        "\n  review {} then run `{}`",
        task.dir.join(crate::manifest::DIR).display(),
        trust_command(task)
    ));
    anyhow!(msg)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

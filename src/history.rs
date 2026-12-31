//! What is kept of a destroyed task's agent sessions. When `reap` deletes a
//! task for good, the folder the agent filed that task's sessions in (see
//! `[agent] sessions`) is moved into `<state>/history/` and kept there for
//! `[reap] history_days`, then deleted. Moved, never opened: the tool does
//! not read or interpret a conversation, and nothing here looks inside a
//! file.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::Paths;
use crate::layout::Task;
use crate::ui;

pub const HISTORY_DAYS: u64 = 30;

pub fn dir(paths: &Paths) -> PathBuf {
    paths.state.join("history")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn days(paths: &Paths) -> u64 {
    paths.user.reap.history_days.unwrap_or(HISTORY_DAYS)
}

/// The task's session folders on the host: one for each agent that keeps one
/// per working directory and has one for this task. Two agents may file in
/// the same folder, or one inside another's; it is listed, and moves, once.
pub fn sessions(paths: &Paths, task: &Task) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = crate::agent::for_project(paths, &task.project.name)
        .into_iter()
        .filter_map(|named| crate::agent::sessions_dir(&named.agent.ok()?, &task.dir))
        .filter(|dir| dir.is_dir())
        .collect();
    dirs.sort(); // an outer folder before what is in it
    dirs.dedup_by(|inner, outer| inner.starts_with(outer));
    dirs
}

/// Another worktree whose sessions are in the same folder, by its label.
/// The folder's name is the agent's own encoding of the working directory,
/// and that encoding is not one-to-one: `a-b/c` and `a/b-c` are the same
/// name. A folder two tasks write to is not the reaped one's to take.
///
/// An error when the worktrees could not all be listed: the caller leaves
/// the folder, since "could not look" is not "nobody else".
pub fn shared_with(paths: &Paths, task: &Task, sessions: &Path) -> Result<Option<String>> {
    for project in crate::layout::projects(&paths.root)? {
        // each project's tasks file their sessions where its own agents say;
        // a project with no agent configured files none, and one with an
        // agent that does not resolve cannot say where that one files them
        let agents = crate::agent::all(paths, &project.name)
            .with_context(|| format!("{}'s agents", project.name))?;
        let mut others: Vec<Task> = project
            .task(crate::layout::INTEGRATION_DIR)
            .into_iter()
            .collect();
        others.extend(project.tasks()?);
        for other in others {
            // the same folder, or one inside the other: moving it takes both
            let shares =
                |theirs: PathBuf| theirs.starts_with(sessions) || sessions.starts_with(&theirs);
            if other.dir != task.dir
                && agents
                    .iter()
                    .filter_map(|agent| crate::agent::sessions_dir(agent, &other.dir))
                    .any(shares)
            {
                return Ok(Some(other.label()));
            }
        }
    }
    Ok(None)
}

/// Called once the task's worktree is gone, with the folder found before
/// it went. Never fails the reap: a folder that cannot be moved stays where
/// it is and is named.
pub fn keep(paths: &Paths, project: &str, slug: &str, sessions: &Path) {
    let keep_days = days(paths);
    let done = if keep_days == 0 {
        std::fs::remove_dir_all(sessions)
            .with_context(|| format!("removing {}", sessions.display()))
            .map(|()| ui::note("agent sessions removed with the task ([reap] history_days = 0)"))
    } else {
        store(paths, project, slug, sessions).map(|dest| {
            ui::note(format!(
                "agent sessions kept for {keep_days} days in {}",
                dest.display()
            ))
        })
    };
    if let Err(e) = done {
        ui::note(format!(
            "agent sessions left where they are, {} ({e:#})",
            sessions.display()
        ));
    }
    prune(paths);
}

fn store(paths: &Paths, project: &str, slug: &str, sessions: &Path) -> Result<PathBuf> {
    let root = dir(paths);
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
    }
    let mut dest = root.join(format!("{project}--{slug}.{}", now()));
    let mut n = 1;
    while dest.exists() {
        dest = root.join(format!("{project}--{slug}.{}-{n}", now()));
        n += 1;
    }
    if std::fs::rename(sessions, &dest).is_err() {
        // another filesystem: copy the tree, then drop the original
        crate::carry::copy_tree(sessions, &dest)?;
        std::fs::remove_dir_all(sessions)
            .with_context(|| format!("removing {}", sessions.display()))?;
    }
    Ok(dest)
}

/// When a kept folder was stored: the number after the last dot of its name.
fn stored_at(name: &str) -> Option<u64> {
    let (_, stamp) = name.rsplit_once('.')?;
    let secs = stamp.split('-').next()?;
    secs.parse().ok().filter(|t| *t > 0)
}

/// Delete what has been kept longer than `history_days`. A name without a
/// readable time is never old enough.
pub fn prune(paths: &Paths) -> usize {
    let limit = days(paths).saturating_mul(86_400);
    let Ok(rd) = std::fs::read_dir(dir(paths)) else {
        return 0;
    };
    let mut gone = 0;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(at) = stored_at(&name) else { continue };
        if now().saturating_sub(at) >= limit && std::fs::remove_dir_all(entry.path()).is_ok() {
            gone += 1;
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::stored_at;

    #[test]
    fn a_name_without_a_time_is_never_old_enough() {
        assert_eq!(stored_at("a--t.1700000000"), Some(1_700_000_000));
        assert_eq!(stored_at("a--t.1700000000-2"), Some(1_700_000_000));
        assert_eq!(stored_at("a--v1.2.1700000000"), Some(1_700_000_000));
        assert_eq!(stored_at("a--t"), None);
        assert_eq!(stored_at("a--t.soon"), None);
        assert_eq!(stored_at("a--t.0"), None);
    }
}

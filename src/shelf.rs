//! The shelf: tasks put away by `reap`, kept whole. A marker per task in
//! `<state>/shelved/<project>--<slug>` says when and why; the worktree, the
//! branch and the stack's volumes stay as they were, and the task drops off
//! `ls` until something takes it back. "Finished" is a guess (a PR merged
//! while more work was coming, an empty task started a minute ago), so the
//! default reclaim is the one that can be undone, and deleting is its own
//! step with its own word.

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::config::Paths;
use crate::layout::Task;
use crate::ui;

pub const SHELF_DAYS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// Seconds since the epoch; always a real one (see `parse`).
    pub shelved_at: u64,
    pub reason: String,
}

impl Marker {
    pub fn age_days(&self) -> u64 {
        now().saturating_sub(self.shelved_at) / 86_400
    }

    fn render(&self) -> String {
        format!("shelved: {}\nreason: {}\n", self.shelved_at, self.reason)
    }

    /// A marker without a readable timestamp (an empty file, a truncated
    /// write) is not a marker: reading it as "shelved at the epoch" would
    /// make it the oldest on the shelf and so the first to be expired.
    fn parse(text: &str) -> Option<Marker> {
        let mut shelved_at = None;
        let mut reason = String::new();
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("shelved:") {
                shelved_at = v.trim().parse::<u64>().ok().filter(|t| *t > 0);
            } else if let Some(v) = line.strip_prefix("reason:") {
                reason = v.trim().to_string();
            }
        }
        Some(Marker {
            shelved_at: shelved_at?,
            reason,
        })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn dir(paths: &Paths) -> PathBuf {
    paths.state.join("shelved")
}

fn path(paths: &Paths, project: &str, slug: &str) -> PathBuf {
    dir(paths).join(format!("{project}--{slug}"))
}

pub fn read(paths: &Paths, project: &str, slug: &str) -> Option<Marker> {
    std::fs::read_to_string(path(paths, project, slug))
        .ok()
        .and_then(|t| Marker::parse(&t))
}

pub fn put(paths: &Paths, project: &str, slug: &str, reason: &str) -> Result<()> {
    let d = dir(paths);
    std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
    let marker = Marker {
        shelved_at: now(),
        reason: reason.to_string(),
    };
    let target = path(paths, project, slug);
    // beside the target and renamed over it, so a reader never sees half a marker
    let partial = d.join(format!(".{project}--{slug}.{}", std::process::id()));
    std::fs::write(&partial, marker.render())
        .and_then(|()| std::fs::rename(&partial, &target))
        .with_context(|| format!("writing {}", target.display()))
}

/// Take a task off the shelf; true when it was on it. A marker that cannot
/// be removed is an error, not "was not shelved": the task would stay hidden.
pub fn take(paths: &Paths, project: &str, slug: &str) -> Result<bool> {
    let target = path(paths, project, slug);
    match std::fs::remove_file(&target) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", target.display())),
    }
}

/// Working on a task is the clearest "not finished" there is, so every verb
/// that works on one takes it off the shelf without being asked.
pub fn unshelve(paths: &Paths, task: &Task) -> Result<()> {
    if take(paths, &task.project.name, &task.slug)? {
        ui::note(format!(
            "{} was shelved; it is back on the list",
            task.label()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_round_trips() {
        let m = Marker {
            shelved_at: 1_700_000_000,
            reason: "merged".to_string(),
        };
        assert_eq!(Marker::parse(&m.render()), Some(m));
    }

    #[test]
    fn a_marker_without_a_timestamp_is_not_one() {
        assert_eq!(Marker::parse(""), None);
        assert_eq!(Marker::parse("reason: merged\n"), None);
        assert_eq!(Marker::parse("shelved: soon\nreason: merged\n"), None);
        assert_eq!(Marker::parse("shelved: 0\n"), None);
    }
}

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
    /// Seconds since the epoch.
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

    fn parse(text: &str) -> Marker {
        let mut m = Marker {
            shelved_at: 0,
            reason: String::new(),
        };
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("shelved:") {
                m.shelved_at = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("reason:") {
                m.reason = v.trim().to_string();
            }
        }
        m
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
        .map(|t| Marker::parse(&t))
}

pub fn put(paths: &Paths, project: &str, slug: &str, reason: &str) -> Result<()> {
    let d = dir(paths);
    std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
    let marker = Marker {
        shelved_at: now(),
        reason: reason.to_string(),
    };
    let target = path(paths, project, slug);
    std::fs::write(&target, marker.render())
        .with_context(|| format!("writing {}", target.display()))
}

/// Take a task off the shelf; true when it was on it.
pub fn take(paths: &Paths, project: &str, slug: &str) -> bool {
    std::fs::remove_file(path(paths, project, slug)).is_ok()
}

/// Working on a task is the clearest "not finished" there is, so every verb
/// that works on one takes it off the shelf without being asked.
pub fn unshelve(paths: &Paths, task: &Task) {
    if take(paths, &task.project.name, &task.slug) {
        ui::note(format!(
            "{} was shelved; it is back on the list",
            task.label()
        ));
    }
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
        assert_eq!(Marker::parse(&m.render()), m);
    }
}

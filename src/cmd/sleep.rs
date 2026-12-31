//! `sleep [--apply] [--json] [--idlest] [--idle-hours H]`: stop the stacks
//! nobody has used for a while. A stopped stack is `down`, never
//! `down --destroy`: its volumes, its worktree, its port claim and its
//! route record all stay, and `up` brings it back as it was. So do `sh` and
//! `agent`, which wake a stack that was put to sleep (not one taken down by
//! hand).
//!
//! "Used" is the newest of three kinds of signal, all of them timestamps:
//!
//! - the agents: the newest file in any one's session folder for the task
//!   (see `sessions` in the config). Only modification times are read, never a file.
//! - the work: the last commit, and the newest uncommitted file.
//! - the stack: when it was last brought up.
//!
//! A stack that cannot be dated is never stopped. `[sleep] busy` names a
//! command that is asked per stack (`DEV_PROJECT`, `DEV_SLUG`,
//! `DEV_WORKTREE`); exit 0 means someone is in it, and it stays up however
//! idle it looks. A command that cannot be run has not said no.
//!
//! Without `--apply` nothing is stopped. `--idlest` picks only the one
//! stack that has been idle longest, threshold or not (though never one
//! used in the last half hour): what a caller under memory pressure asks
//! for.

use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use crate::cli::SleepArgs;
use crate::config::Paths;
use crate::layout::{self, Task};
use crate::manifest::{self, Driver};
use crate::ui::{self, BIN};
use crate::{git, launch, routes, stack, trust};

pub const IDLE_HOURS: f64 = 8.0;
/// `--idlest` never takes a stack used this recently.
const IDLEST_FLOOR_HOURS: f64 = 0.5;
fn marker(paths: &Paths, project: &str, slug: &str) -> PathBuf {
    paths
        .state
        .join("asleep")
        .join(format!("{project}--{slug}"))
}

/// Was this task's stack stopped by `sleep` and not brought up since?
pub fn asleep(paths: &Paths, task: &Task) -> bool {
    marker(paths, &task.project.name, &task.slug).is_file()
}

/// `up` and `down` both end a sleep: one by waking, one by making it deliberate.
pub fn clear(paths: &Paths, project: &str, slug: &str) {
    let _ = std::fs::remove_file(marker(paths, project, slug));
}

fn mark(paths: &Paths, task: &Task, idle_hours: f64) -> Result<()> {
    let path = marker(paths, &task.project.name, &task.slug);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        path,
        format!("asleep: {}\nidle_hours: {idle_hours:.1}\n", now()),
    )?;
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn mtime(path: &Path) -> Option<u64> {
    let m = std::fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs())
}

/// The newest modification time under `dir`, a few levels down. Names and
/// times only. A folder that is not there has no sessions; one that cannot
/// be read is an error, because "could not look" is not "nothing recent".
fn newest_under(dir: &Path, depth: u32) -> std::io::Result<Option<u64>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut newest = None;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let at = if entry.file_type()?.is_dir() && depth > 0 {
            newest_under(&path, depth - 1)?
        } else {
            mtime(&path)
        };
        newest = newest.max(at);
    }
    Ok(newest)
}

/// The newest uncommitted file's time: edits nobody has committed yet.
/// Every entry is looked at; the newest edit may be the last one listed.
fn newest_edit(worktree: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["status", "--porcelain", "-z", "-uall"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut newest = None;
    let mut entries = out.stdout.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        // `XY path`; a rename or copy is followed by the path it came from
        if matches!(entry[0], b'R' | b'C') {
            entries.next();
        }
        let path = std::ffi::OsStr::from_bytes(&entry[3..]);
        newest = newest.max(mtime(&worktree.join(path)));
    }
    newest
}

/// When the task was last used, and which signal said so. An error when a
/// signal that exists could not be read: the caller keeps such a stack.
fn last_use(paths: &Paths, task: &Task) -> std::io::Result<Option<(u64, &'static str)>> {
    // an agent that is configured but does not resolve cannot say when it
    // was last used, which is not the same as "never": keep the stack
    let agents = crate::agent::all(paths, &task.project.name)
        .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
    let mut agent = None;
    for a in &agents {
        if let Some(dir) = crate::agent::sessions_dir(a, &task.dir) {
            agent = agent.max(newest_under(&dir, 3)?);
        }
    }
    let commit = git::probe(&task.dir, &["log", "-1", "--format=%ct"])
        .and_then(|t| t.trim().parse::<u64>().ok());
    let edit = newest_edit(&task.dir);
    let started = [launch::run_path(&task.dir), launch::log_path(&task.dir)]
        .iter()
        .filter_map(|p| mtime(p))
        .max();
    Ok([
        (agent, "agent"),
        (edit, "edit"),
        (commit, "commit"),
        (started, "stack"),
    ]
    .into_iter()
    .filter_map(|(at, signal)| at.map(|at| (at, signal)))
    .max_by_key(|(at, _)| *at))
}

/// `[sleep] busy`: exit 0 means in use.
fn busy(paths: &Paths, task: &Task) -> bool {
    let Some(cmd) = paths.user.sleep.busy.as_ref() else {
        return false;
    };
    match Command::new("sh")
        .args(["-c", cmd])
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir)
        .current_dir(&task.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        // a question that could not be asked has not been answered "idle"
        Err(_) => true,
    }
}

/// Is the task's stack running? `None` when it has none, or it cannot be
/// asked without running something the user has not approved.
fn running(paths: &Paths, task: &Task) -> Option<stack::Prepared> {
    if !manifest::path(&task.dir).is_file() {
        return None;
    }
    if !matches!(
        trust::status(&paths.state, task),
        Ok(trust::Status::Trusted { .. })
    ) {
        return None;
    }
    let p = stack::prepare(paths, task).ok()?;
    let up = match p.manifest.stack.driver {
        Driver::Compose => {
            let runtime = p.runtime.as_ref()?;
            runtime
                .container_id(&p.name, &p.manifest.stack.app)
                .and_then(|id| runtime.state(&id))
                .as_deref()
                == Some("running")
        }
        // a host process: its preview port is what there is to ask
        Driver::Script => routes::read(&paths.stacks_dir(), &task.project.name, &task.slug)
            .and_then(|r| r.preview().map(|(_, port)| routes::port_answers(*port)))
            .unwrap_or(false),
    };
    up.then_some(p)
}

#[derive(Serialize)]
struct Report {
    format: u32,
    idle_hours: f64,
    idlest: bool,
    applied: bool,
    stacks: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    project: String,
    task: String,
    worktree: String,
    /// Hours since it was last used; absent when nothing dates it.
    idle_hours: Option<f64>,
    /// Seconds since the epoch.
    last_used: Option<u64>,
    /// `agent`, `edit`, `commit` or `stack`.
    signal: Option<String>,
    /// `stop` (it would be, or was, stopped), `keep`, or `failed`.
    action: String,
    reason: String,
}

pub fn run(paths: &Paths, args: SleepArgs) -> Result<()> {
    let threshold = args
        .idle_hours
        .or(paths.user.sleep.idle_hours)
        .unwrap_or(IDLE_HOURS);
    if !threshold.is_finite() || threshold < 0.0 {
        anyhow::bail!("idle hours must be a number, zero or more (got {threshold})");
    }
    let mut found: Vec<(stack::Prepared, Entry)> = Vec::new();
    for project in layout::projects(&paths.root)? {
        // `main` too: an idle integration stack holds as much as an idle task's
        let mut tasks: Vec<Task> = project.task(layout::INTEGRATION_DIR).into_iter().collect();
        tasks.extend(project.tasks()?);
        for task in tasks {
            let Some(prepared) = running(paths, &task) else {
                continue;
            };
            let (used, unread) = match last_use(paths, &task) {
                Ok(used) => (used, None),
                Err(e) => (None, Some(e)),
            };
            let idle = used.map(|(at, _)| now().saturating_sub(at) as f64 / 3600.0);
            let (action, reason) = if launch::in_progress(&task.dir).is_some() {
                ("keep", "still coming up".to_string())
            } else if let Some(e) = unread {
                ("keep", format!("its last use could not be read ({e})"))
            } else if busy(paths, &task) {
                ("keep", "in use ([sleep] busy)".to_string())
            } else {
                match idle {
                    None => ("keep", "nothing dates its last use".to_string()),
                    Some(h) if args.idlest && h < IDLEST_FLOOR_HOURS => {
                        ("keep", format!("used {:.0} minutes ago", h * 60.0))
                    }
                    // decided below, once every stack has been seen
                    Some(_) if args.idlest => ("keep", "not the idlest".to_string()),
                    Some(h) if h >= threshold => ("stop", format!("idle {h:.1}h")),
                    Some(h) => ("keep", format!("used {h:.1}h ago")),
                }
            };
            found.push((
                prepared,
                Entry {
                    project: task.project.name.clone(),
                    task: task.slug.clone(),
                    worktree: task.dir.to_string_lossy().into_owned(),
                    idle_hours: idle.map(|h| (h * 10.0).round() / 10.0),
                    last_used: used.map(|(at, _)| at),
                    signal: used.map(|(_, s)| s.to_string()),
                    action: action.to_string(),
                    reason,
                },
            ));
        }
    }
    if args.idlest {
        let pick = found
            .iter()
            .enumerate()
            .filter(|(_, (_, e))| e.reason == "not the idlest")
            // by the time itself: the hours shown are rounded, and two
            // stacks minutes apart would tie
            .min_by_key(|(_, (_, e))| e.last_used.unwrap_or(u64::MAX))
            .map(|(i, _)| i);
        if let Some(i) = pick {
            let e = &mut found[i].1;
            e.action = "stop".to_string();
            e.reason = format!("the idlest, {:.1}h", e.idle_hours.unwrap_or(0.0));
        }
    }
    if args.apply {
        for (prepared, entry) in &mut found {
            if entry.action != "stop" {
                continue;
            }
            // the launch could have started since it was looked at
            if launch::in_progress(&prepared.task.dir).is_some() {
                entry.action = "keep".to_string();
                entry.reason = "started coming up".to_string();
                continue;
            }
            // and it could have been used: the other stacks were looked at
            // in between, and a hook or a slow disk makes that a while
            let again = last_use(paths, &prepared.task);
            let used_since = match &again {
                Ok(Some((at, _))) => Some(*at) > entry.last_used,
                Ok(None) => false,
                Err(_) => true,
            };
            if used_since || busy(paths, &prepared.task) {
                entry.action = "keep".to_string();
                entry.reason = "used since it was looked at".to_string();
                continue;
            }
            if !args.json {
                ui::step(format!(
                    "stopping {} ({})",
                    prepared.task.label(),
                    entry.reason
                ));
            }
            // Marked first, and the stack stopped only once it is: a
            // stopped stack with no marker is one `sh` would refuse to
            // wake. A marker beside a stack that did not stop, or stopped
            // halfway, only means the next `sh` brings it up again.
            match mark(paths, &prepared.task, entry.idle_hours.unwrap_or_default())
                .and_then(|()| prepared.down_asleep(paths))
            {
                Ok(()) => {}
                Err(e) => {
                    entry.action = "failed".to_string();
                    entry.reason = format!("{e:#}");
                }
            }
        }
    }
    let failed = found.iter().filter(|(_, e)| e.action == "failed").count();
    let report = Report {
        format: 1,
        idle_hours: threshold,
        idlest: args.idlest,
        applied: args.apply,
        stacks: found.into_iter().map(|(_, e)| e).collect(),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        table(&report);
    }
    if failed > 0 {
        anyhow::bail!("{failed} stack(s) did not stop");
    }
    Ok(())
}

fn table(report: &Report) {
    if report.stacks.is_empty() {
        ui::step("no stacks are running");
        return;
    }
    let width = report
        .stacks
        .iter()
        .map(|e| e.project.len() + e.task.len() + 1)
        .max()
        .unwrap_or(4)
        .max(4);
    println!(
        "{:<width$}  {:>8}  {:<6}  {:<6}  WHY",
        "TASK", "IDLE", "SIGNAL", ""
    );
    for e in &report.stacks {
        let verdict = match (e.action.as_str(), report.applied) {
            ("stop", true) => "asleep",
            ("stop", false) => "stop",
            ("failed", _) => "FAILED",
            _ => "keep",
        };
        println!(
            "{:<width$}  {:>8}  {:<6}  {:<6}  {}",
            format!("{}/{}", e.project, e.task),
            e.idle_hours
                .map(|h| format!("{h:.1}h"))
                .unwrap_or_else(|| "?".to_string()),
            e.signal.as_deref().unwrap_or("-"),
            verdict,
            e.reason
        );
    }
    let stops = report.stacks.iter().filter(|e| e.action == "stop").count();
    if stops == 0 {
        ui::step("nothing to stop");
    } else if report.applied {
        ui::step(format!(
            "{stops} stopped; nothing was deleted, and `{BIN} up <task>` brings one back"
        ));
    } else {
        ui::step(format!(
            "{stops} would be stopped; `{BIN} sleep --apply` does it"
        ));
    }
}

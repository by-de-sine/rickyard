//! `reap [--list] [--yes] [--expired|--destroy] [<project>] [<task>]`: put
//! away what is done. Only `reclaim`-flagged rows are ever offered.
//!
//! The default **shelves**: the stack stops (memory is scarce, and a stopped
//! stack restarts in a minute), and a marker takes the task off `ls`. The
//! worktree, the branch and the volumes stay, and `unreap`, or working on
//! the task, undoes it, because "finished" is a guess that is sometimes
//! wrong. Deleting is a second step with its own word: `--expired` for what
//! has sat on the shelf `--shelf-days`, `--destroy` for anything finished,
//! now.
//!
//! A row is deleted only if the worktree still sits at the HEAD it was
//! scanned at and is clean, and its shelf marker is as it was. Stack down
//! with volumes first, or nothing. `git worktree remove` refuses dirty on
//! its own. The branch is deleted only when merged or empty and kept when
//! closed-not-merged. The route record goes. The agent's sessions for the
//! task are moved into the state directory and kept `[reap] history_days`
//! (see `history.rs`).
//!
//! A task with no commits is finished at once, unless `--empty-after DAYS`
//! (or `[reap] empty_after`) says how long one may sit before it is.

use anyhow::{bail, Context, Result};
use std::io::{BufRead, IsTerminal, Write};

use crate::cli::ReapArgs;
use crate::config::Paths;
use crate::layout::{self, Project};
use crate::lifecycle::{self, Row, State};
use crate::ui::{self, BIN};
use crate::{git, manifest, routes, shelf, stack};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Shelve,
    Expired,
    Destroy,
}

pub fn run(paths: &Paths, args: ReapArgs) -> Result<()> {
    let (projects, only): (Vec<Project>, Option<String>) = match args.names.as_slice() {
        [] => (layout::projects(&paths.root)?, None),
        [p] => (
            vec![layout::project(&paths.root, p)
                .ok_or_else(|| anyhow::anyhow!("no project named {p}"))?],
            None,
        ),
        [p, s] => (
            vec![layout::project(&paths.root, p)
                .ok_or_else(|| anyhow::anyhow!("no project named {p}"))?],
            Some(s.clone()),
        ),
        _ => bail!("say `{BIN} reap [<project>] [<task>]`"),
    };
    let options = lifecycle::Options {
        fetch: true,
        annotate: false,
        empty_after: args.empty_after,
    };
    let rows = lifecycle::scan(paths, &projects, &options)?;
    let mode = if args.destroy {
        Mode::Destroy
    } else if args.expired {
        Mode::Expired
    } else {
        Mode::Shelve
    };
    let shelf_days = args
        .shelf_days
        .or(paths.user.reap.shelf_days)
        .unwrap_or(shelf::SHELF_DAYS);
    let candidates: Vec<&Row> = rows
        .iter()
        .filter(|r| r.flags.iter().any(|f| f == "reclaim"))
        .filter(|r| match mode {
            Mode::Shelve => r.shelved.is_none(),
            Mode::Expired => r.shelved.as_ref().is_some_and(|s| s.days >= shelf_days),
            Mode::Destroy => true,
        })
        .filter(|r| only.as_deref().is_none_or(|s| s == r.task))
        .collect();
    if let Some(slug) = &only {
        if candidates.is_empty() {
            let row = rows.iter().find(|r| &r.task == slug);
            match row {
                Some(r) if r.flags.iter().any(|f| f == "reclaim") => bail!(
                    "{}/{} is finished but {}; `{BIN} reap --list` shows what is",
                    r.project,
                    r.task,
                    match (mode, &r.shelved) {
                        (Mode::Shelve, Some(_)) => "already shelved".to_string(),
                        (Mode::Expired, Some(s)) => format!(
                            "only {} days on the shelf (--shelf-days {shelf_days})",
                            s.days
                        ),
                        _ => "was not offered".to_string(),
                    }
                ),
                Some(r) => bail!(
                    "{}/{} is {} with flags [{}]; only reclaim-flagged tasks are reaped",
                    r.project,
                    r.task,
                    r.state.word(),
                    r.flags.join(", ")
                ),
                None => bail!("no task {slug} in {}", projects[0].name),
            }
        }
    }
    if candidates.is_empty() {
        ui::step(if mode == Mode::Shelve {
            "nothing to reclaim"
        } else {
            "nothing to delete"
        });
        return Ok(());
    }
    match mode {
        Mode::Shelve => ui::step(format!(
            "shelve (stack stopped, nothing deleted; `{BIN} unreap` undoes it):"
        )),
        _ => ui::step("DELETE for good (stack and volumes, worktree, merged branch):"),
    }
    for row in &candidates {
        println!(
            "{}/{}  {}{}  {}",
            row.project,
            row.task,
            row.state.word(),
            row.pr
                .as_ref()
                .map(|p| format!(" #{}", p.number))
                .unwrap_or_default(),
            row.worktree
        );
    }
    if args.list {
        return Ok(());
    }
    let mut reaped = 0;
    let mut failed = 0;
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|c| c.canonicalize().ok());
    let mut gone_here: Option<String> = None;
    for row in candidates {
        if let Some(why) = lifecycle::vetoed(paths, row) {
            ui::step(format!("{}/{} kept: {why}", row.project, row.task));
            continue;
        }
        if !args.yes && !confirm(row, mode)? {
            ui::step(format!("{}/{} kept", row.project, row.task));
            continue;
        }
        let worktree = std::path::Path::new(&row.worktree).canonicalize().ok();
        let done = if mode == Mode::Shelve {
            shelve_one(paths, row)
        } else {
            reap_one(paths, row)
        };
        match done {
            Ok(()) => {
                reaped += 1;
                if let (Some(c), Some(w), true) = (&cwd, &worktree, mode != Mode::Shelve) {
                    if c.starts_with(w) {
                        gone_here = Some(format!("{}/{}", row.project, row.task));
                    }
                }
            }
            Err(e) => {
                failed += 1;
                ui::step(format!("{}/{} not reclaimed: {e:#}", row.project, row.task));
            }
        }
    }
    ui::step(format!(
        "{} {reaped}",
        if mode == Mode::Shelve {
            "shelved"
        } else {
            "reclaimed"
        }
    ));
    if let Some(label) = gone_here {
        ui::note(format!(
            "this shell was in {label}, which is gone; cd {}",
            paths.root.display()
        ));
    }
    if failed > 0 {
        bail!(
            "{failed} could not be {}",
            if mode == Mode::Shelve {
                "shelved"
            } else {
                "reclaimed"
            }
        );
    }
    Ok(())
}

fn confirm(row: &Row, mode: Mode) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("say --yes to reap without a terminal (or --list to only look)");
    }
    eprint!(
        "{} {}/{} ({})? [y/N] ",
        if mode == Mode::Shelve {
            "shelve"
        } else {
            "DELETE"
        },
        row.project,
        row.task,
        row.state.word()
    );
    std::io::stderr().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// Stop the stack (keeping its volumes and route), then write the marker.
/// Nothing is deleted, so none of the guards `reap_one` needs apply.
fn shelve_one(paths: &Paths, row: &Row) -> Result<()> {
    let project = layout::project(&paths.root, &row.project).context("project vanished")?;
    let task = project.task(&row.task).context("worktree vanished")?;
    ui::step(format!(
        "shelving {}/{} ({})",
        row.project,
        row.task,
        row.state.word()
    ));
    // held to the end, so a `reap --destroy` cannot start tearing it down
    // between the stack stopping and the marker landing
    let shelf_lock = shelf::lock(paths, &row.project, &row.task)?;
    let brought_up = routes::read(&paths.stacks_dir(), &row.project, &row.task).is_some()
        || paths.task_dir(&row.project, &row.task).exists();
    if brought_up && !manifest::path(&task.dir).is_file() {
        // nothing is being deleted, so shelve it, but say what is left running
        ui::note(format!(
            "its stack is still running: {}/{} is no longer in the worktree, so `{BIN} down` \
             cannot stop it until that is restored",
            manifest::DIR,
            manifest::FILE
        ));
    } else if brought_up {
        // A stack that will not stop is not a reason to refuse: nothing is
        // being deleted, and `down` is still there to try again.
        let stopped = stack::prepare(paths, &task).and_then(|p| p.down(paths, false));
        if let Err(e) = stopped {
            ui::note(format!(
                "its stack did not stop ({e:#}); shelved anyway: `{BIN} down {} {}`",
                row.project, row.task
            ));
        }
    }
    shelf_lock.put(row.state.word())?;
    ui::note(format!(
        "shelved; `{BIN} unreap {} {}` brings it back",
        row.project, row.task
    ));
    Ok(())
}

fn reap_one(paths: &Paths, row: &Row) -> Result<()> {
    let project = layout::project(&paths.root, &row.project).context("project vanished")?;
    let task = project.task(&row.task).context("worktree vanished")?;
    // Held until the task is gone: `unreap` and every verb that works on a
    // task take the same lock to clear the marker, so none can slip in
    // between the check below and the first thing deleted.
    let shelf_lock = shelf::lock(paths, &row.project, &row.task)?;
    // still what we looked at?
    unmoved(&task.dir, row)?;
    // An `unreap`, or going back to work on it, between the list and now. The
    // generation tells a marker put back within the same second from the one
    // that was scanned.
    let scanned = row
        .shelved
        .as_ref()
        .map(|s| (s.since, s.generation.as_str()));
    let now = shelf_lock.read();
    if now.as_ref().map(|m| (m.shelved_at, m.generation.as_str())) != scanned {
        bail!("taken off the shelf (or shelved again) since it was listed; run reap again");
    }
    if git::is_dirty(&task.dir)? {
        bail!("dirty since the scan");
    }
    ui::step(format!(
        "reaping {}/{} ({})",
        row.project,
        row.task,
        row.state.word()
    ));
    // stack down with volumes first, or nothing: a route record or the
    // task's state directory means the stack was brought up and not
    // destroyed (a stack with no preview port publishes no record), and only
    // then is there anything to take down (which needs the trust approvals,
    // like any verb that runs the stack)
    let brought_up = routes::read(&paths.stacks_dir(), &row.project, &row.task).is_some()
        || paths.task_dir(&row.project, &row.task).exists();
    if brought_up {
        // "or nothing" includes the branch that deleted its own manifest:
        // without it there is no way to take the stack down from here, and
        // removing the worktree would leave it running with nothing to name it
        if !manifest::path(&task.dir).is_file() {
            bail!(
                "its stack was brought up and {}/{} is no longer in the worktree to take it \
                 down with; restore it and `{BIN} down --destroy {} {}`, then reap",
                manifest::DIR,
                manifest::FILE,
                row.project,
                row.task
            );
        }
        let prepared = stack::prepare(paths, &task)?;
        prepared.down(paths, true)?;
        // teardown takes a while, and a detached checkout is clean too
        unmoved(&task.dir, row).context("its stack is down, and the worktree is kept")?;
    }
    // found now, while there is still a worktree to name it by
    let sessions: Vec<_> = crate::history::sessions(paths, &task)
        .into_iter()
        .map(|dir| {
            let shared = crate::history::shared_with(paths, &task, &dir);
            (dir, shared)
        })
        .collect();
    git::run(
        &project.bare(),
        &["worktree", "remove", &task.dir.to_string_lossy()],
    )?;
    ui::note(format!("worktree {} removed", task.dir.display()));
    for (sessions, shared) in sessions {
        match shared {
            Ok(Some(other)) => ui::note(format!(
                "agent sessions left where they are, {}: {other} keeps its sessions in the \
                 same folder",
                sessions.display()
            )),
            Err(e) => ui::note(format!(
                "agent sessions left where they are, {}: could not tell whether another task \
                 shares the folder ({e:#})",
                sessions.display()
            )),
            Ok(None) => crate::history::keep(paths, &row.project, &row.task, &sessions),
        }
    }
    if let Some(branch) = &row.branch {
        match row.state {
            State::Merged | State::Empty => {
                delete_branch(&project, branch, &row.head).with_context(|| {
                    format!("the worktree is removed, but branch {branch} is kept")
                })?;
                ui::note(format!("branch {branch} deleted ({})", row.state.word()));
            }
            State::Abandoned => ui::note(format!("branch {branch} kept (closed, not merged)")),
            _ => {}
        }
    }
    let dir = paths.task_dir(&row.project, &row.task);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
    // what was seeded into the env file goes with it; `down --destroy` kept
    // both, since the worktree outlives the stack
    let _ = std::fs::remove_file(crate::secrets::record_path(paths, &row.project, &row.task));
    // the task is gone; a marker that will not go is harmless, and `task` clears it
    let _ = shelf_lock.take();
    Ok(())
}

/// The worktree is on the branch and commit that were scanned.
fn unmoved(dir: &std::path::Path, row: &Row) -> Result<()> {
    let head = git::probe(dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    if head != row.head {
        bail!(
            "HEAD moved since the scan ({} -> {})",
            git::short(&row.head),
            git::short(&head)
        );
    }
    if git::head_branch(dir) != row.branch {
        bail!("another branch was checked out since the scan");
    }
    Ok(())
}

/// Delete `branch` only while it still points at `head` and no worktree has
/// it checked out.
pub fn delete_branch(project: &Project, branch: &str, head: &str) -> Result<()> {
    let bare = project.bare();
    let full = format!("refs/heads/{branch}");
    let held = git::run(&bare, &["worktree", "list", "--porcelain"])?;
    if held.lines().any(|l| l == format!("branch {full}")) {
        bail!("it is checked out in another worktree");
    }
    git::run(&bare, &["update-ref", "-d", &full, head])?;
    // its upstream settings go with it; there may be none
    let _ = git::probe(
        &bare,
        &["config", "--remove-section", &format!("branch.{branch}")],
    );
    Ok(())
}

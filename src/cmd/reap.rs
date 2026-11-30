//! `reap [--list] [--yes] [<project>] [<task>]`: give back what is done.
//! Only `reclaim`-flagged rows are ever offered. A row is acted on only if
//! the worktree still sits at the HEAD it was scanned at and is clean.
//! Stack down with volumes first, or nothing. `git worktree remove` refuses
//! dirty on its own. The branch is deleted only when merged or empty and
//! kept when closed-not-merged. The route record goes.

use anyhow::{bail, Context, Result};
use std::io::{BufRead, IsTerminal, Write};

use crate::cli::ReapArgs;
use crate::config::Paths;
use crate::layout::{self, Project};
use crate::lifecycle::{self, Row, State};
use crate::ui::{self, BIN};
use crate::{git, manifest, routes, stack};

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
    let rows = lifecycle::scan(paths, &projects, &lifecycle::Options { fetch: true })?;
    let candidates: Vec<&Row> = rows
        .iter()
        .filter(|r| r.flags.iter().any(|f| f == "reclaim"))
        .filter(|r| only.as_deref().is_none_or(|s| s == r.task))
        .collect();
    if let Some(slug) = &only {
        if candidates.is_empty() {
            let row = rows.iter().find(|r| &r.task == slug);
            match row {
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
        ui::step("nothing to reclaim");
        return Ok(());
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
    for row in candidates {
        if let Some(why) = lifecycle::vetoed(paths, row) {
            ui::step(format!("{}/{} kept: {why}", row.project, row.task));
            continue;
        }
        if !args.yes && !confirm(row)? {
            ui::step(format!("{}/{} kept", row.project, row.task));
            continue;
        }
        match reap_one(paths, row) {
            Ok(()) => reaped += 1,
            Err(e) => ui::step(format!("{}/{} kept: {e:#}", row.project, row.task)),
        }
    }
    ui::step(format!("reclaimed {reaped}"));
    Ok(())
}

fn confirm(row: &Row) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("say --yes to reap without a terminal (or --list to only look)");
    }
    eprint!(
        "reap {}/{} ({})? [y/N] ",
        row.project,
        row.task,
        row.state.word()
    );
    std::io::stderr().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn reap_one(paths: &Paths, row: &Row) -> Result<()> {
    let project = layout::project(&paths.root, &row.project).context("project vanished")?;
    let task = project.task(&row.task).context("worktree vanished")?;
    // still what we looked at?
    let head = git::probe(&task.dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    if head != row.head {
        bail!(
            "HEAD moved since the scan ({} -> {})",
            git::short(&row.head),
            git::short(&head)
        );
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
    }
    git::run(
        &project.bare(),
        &["worktree", "remove", &task.dir.to_string_lossy()],
    )?;
    ui::note(format!("worktree {} removed", task.dir.display()));
    if let Some(branch) = &row.branch {
        match row.state {
            State::Merged | State::Empty => {
                git::run(&project.bare(), &["branch", "-D", branch])?;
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
    Ok(())
}

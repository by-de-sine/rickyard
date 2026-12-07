//! `up [<project>] [<task>] [--detach]`: bring the stack up in a detached
//! worker and watch it. Everything that needs the user (the trust refusal,
//! the first-seed yes) happens here in the foreground, before the launch.

use anyhow::{bail, Result};

use crate::cli::UpArgs;
use crate::config::Paths;
use crate::layout::Task;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::ui::{self, BIN};
use crate::{launch, router, routes, secrets, stack};

pub fn run(paths: &Paths, ctx: &Ctx, args: UpArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "up", ProjectAlone::OneTaskPrompt)?;
    crate::shelf::unshelve(paths, &task)?;
    let prepared = stack::prepare(paths, &task)?;
    // said here, in the foreground, and not only in the worker's log
    crate::carry::validate(paths)?;
    confirm_secrets(paths, &task)?;
    router::publish(paths)?;
    let pid = match launch::in_progress(&task.dir) {
        Some(pid) => {
            ui::step(format!(
                "{} is already coming up (pid {pid}); watching",
                task.label()
            ));
            pid
        }
        None => {
            ui::step(format!("bringing {} up", task.label()));
            launch::spawn_worker(&task, &["up"])?
        }
    };
    if args.detach {
        ui::step(format!(
            "launch running as pid {pid}; `{BIN} up {} {}` reattaches, log at {}",
            task.project.name,
            task.slug,
            launch::log_path(&task.dir).display()
        ));
        return Ok(());
    }
    match launch::watch(&task)? {
        launch::Outcome::Done(0) => summary(paths, &task, &prepared),
        launch::Outcome::Done(rc) => bail!(
            "up failed (rc={rc}); the full log is {}",
            launch::log_path(&task.dir).display()
        ),
        launch::Outcome::Quit => Ok(()),
    }
}

/// Bring a task's stack up and wait for it: what a verb that needs the
/// stack running does for one that `sleep` stopped.
pub fn launch_and_wait(paths: &Paths, task: &Task) -> Result<()> {
    confirm_secrets(paths, task)?;
    router::publish(paths)?;
    if launch::in_progress(&task.dir).is_none() {
        launch::spawn_worker(task, &["up"])?;
    }
    match launch::watch(task)? {
        launch::Outcome::Done(0) => Ok(()),
        launch::Outcome::Done(rc) => bail!(
            "up failed (rc={rc}); the full log is {}",
            launch::log_path(&task.dir).display()
        ),
        launch::Outcome::Quit => bail!("{} is still coming up", task.label()),
    }
}

/// Every secret is readable, and the first time for this project the user
/// said yes to seeding them.
fn confirm_secrets(paths: &Paths, task: &Task) -> Result<()> {
    let seeds = secrets::resolve(paths, &task.project.name)?;
    let declared: Vec<secrets::Secret> = seeds.into_iter().map(|s| s.secret).collect();
    secrets::confirm_first(paths, &task.project.name, &declared)
}

/// The block every helper ended with. The url goes to whoever reviews the
/// work, beside the PR link and not in its body: it names this machine, and
/// most of a PR's readers never build here.
pub fn summary(paths: &Paths, task: &Task, prepared: &stack::Prepared) -> Result<()> {
    println!("==> stack up");
    println!("    project   {}", task.project.name);
    println!("    task      {}", task.slug);
    println!("    worktree  {}", task.dir.display());
    match routes::read(&paths.stacks_dir(), &task.project.name, &task.slug) {
        Some(record) => {
            for (i, (host, port)) in record.entries.iter().enumerate() {
                let label = if i == 0 { "url" } else { "also" };
                let state = if routes::port_answers(*port) {
                    "up"
                } else {
                    "not answering yet"
                };
                println!(
                    "    {label:<9} {} (:{port}, {state})",
                    router::url(paths, host)
                );
            }
            println!();
            println!("    Hand the url to your reviewer beside the PR link, not in the PR body: it is this machine's, not the project's.");
        }
        None => println!(
            "    url       none ({} declares no preview port)",
            prepared.task.label()
        ),
    }
    Ok(())
}

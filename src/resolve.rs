//! "Say as little as you can get away with": which task a verb means, from
//! what was typed and where you stand. Pure logic over the names, `$PWD`
//! and the root.
//!
//! - two names are exact; one name is a project if a project has that name,
//!   else a task slug to find; zero names means the worktree you stand in.
//! - a slug held by exactly one project resolves and says what it inferred;
//!   by two projects it refuses and lists; by none it explains how to start one.
//! - a project with exactly one task asks `[Y/n]` before using it, with
//!   `DEV_YES=1` for scripts and a refusal when stdin is not a terminal.
//! - `task` is the one verb that never scans other projects for a slug,
//!   because it can create (see `cmd::task`).

use anyhow::{anyhow, bail, Result};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use crate::layout::{self, Location, Project, Task, INTEGRATION_DIR, RESERVED};
use crate::ui::{self, BIN};

pub struct Ctx {
    pub root: PathBuf,
    pub cwd: PathBuf,
}

/// What a project name alone means to a verb.
#[derive(Clone, Copy)]
pub enum ProjectAlone {
    /// Use its one task after a `[Y/n]`; refuse when it has none or several.
    OneTaskPrompt,
    /// Use its integration worktree.
    Main,
}

pub fn resolve(ctx: &Ctx, names: &[String], verb: &str, alone: ProjectAlone) -> Result<Task> {
    match names {
        [] => from_cwd(ctx, verb, alone),
        [one] => one_name(ctx, one, verb, alone),
        [project, slug] => exact(ctx, project, slug),
        _ => bail!("too many names; say `{BIN} {verb} [<project>] [<task>]`"),
    }
}

/// `<project> <slug>`: both must exist. Reserved names are reachable here.
pub fn exact(ctx: &Ctx, pname: &str, slug: &str) -> Result<Task> {
    let project = layout::project(&ctx.root, pname).ok_or_else(|| no_project(ctx, pname))?;
    if !RESERVED.contains(&slug) {
        layout::validate_slug(slug)?;
    }
    project.task(slug).ok_or_else(|| {
        anyhow!("no task {slug} in {pname}; start one with `{BIN} task {pname} {slug}`")
    })
}

fn one_name(ctx: &Ctx, name: &str, verb: &str, alone: ProjectAlone) -> Result<Task> {
    if let Some(project) = layout::project(&ctx.root, name) {
        return project_alone(&project, verb, alone);
    }
    if !RESERVED.contains(&name) {
        layout::validate_slug(name)?;
    }
    let holders: Vec<Task> = if RESERVED.contains(&name) {
        Vec::new()
    } else {
        layout::projects(&ctx.root)?
            .into_iter()
            .filter_map(|p| p.task(name))
            .collect()
    };
    match holders.len() {
        1 => {
            let task = holders.into_iter().next().expect("one holder");
            ui::step(format!(
                "inferred project {} for task {}",
                task.project.name, task.slug
            ));
            Ok(task)
        }
        0 => Err(anyhow!(
            "no project or task named {name}; start a task with `{BIN} task <project> {name}`{}",
            list_projects(ctx)
        )),
        _ => {
            let list = holders
                .iter()
                .map(|t| format!("  {BIN} {verb} {} {}", t.project.name, t.slug))
                .collect::<Vec<_>>()
                .join("\n");
            Err(anyhow!(
                "task {name} exists in more than one project; say which:\n{list}"
            ))
        }
    }
}

fn project_alone(project: &Project, verb: &str, alone: ProjectAlone) -> Result<Task> {
    match alone {
        ProjectAlone::Main => project
            .task(INTEGRATION_DIR)
            .ok_or_else(|| anyhow!("{} has no {INTEGRATION_DIR}/ worktree", project.name)),
        ProjectAlone::OneTaskPrompt => {
            let tasks = project.tasks()?;
            match tasks.len() {
                0 => bail!(
                    "{p} has no tasks; start one with `{BIN} task {p} <slug>`",
                    p = project.name
                ),
                1 => {
                    let task = tasks.into_iter().next().expect("one task");
                    confirm(&task, verb)?;
                    Ok(task)
                }
                n => {
                    let list = tasks
                        .iter()
                        .map(|t| format!("  {BIN} {verb} {} {}", t.project.name, t.slug))
                        .collect::<Vec<_>>()
                        .join("\n");
                    bail!("{} has {n} tasks; say which:\n{list}", project.name)
                }
            }
        }
    }
}

/// The `[Y/n]` before using a project's only task.
fn confirm(task: &Task, verb: &str) -> Result<()> {
    if ui::yes_from_env() {
        ui::step(format!("using {} (DEV_YES)", task.label()));
        return Ok(());
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!(
            "{p} has one task, {s}; say `{BIN} {verb} {p} {s}` or set DEV_YES=1 \
             (stdin is not a terminal, so I will not guess)",
            p = task.project.name,
            s = task.slug
        );
    }
    eprint!(
        "{} has one task, {}. Use it? [Y/n] ",
        task.project.name, task.slug
    );
    std::io::stderr().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    match line.trim() {
        "" | "y" | "Y" | "yes" => Ok(()),
        _ => bail!("not using {}", task.label()),
    }
}

fn from_cwd(ctx: &Ctx, verb: &str, alone: ProjectAlone) -> Result<Task> {
    match layout::locate(&ctx.root, &ctx.cwd) {
        Location::Task(task) if task.is_integration() => match alone {
            ProjectAlone::Main => Ok(task),
            ProjectAlone::OneTaskPrompt => bail!(
                "standing in {}, which is never a task; say `{BIN} {verb} <project> <task>`",
                task.label()
            ),
        },
        Location::Task(task) => Ok(task),
        Location::Project(project) => project_alone(&project, verb, alone),
        Location::Root | Location::Outside => bail!(
            "not inside a project; say `{BIN} {verb} <project> <task>`{}",
            list_projects(ctx)
        ),
    }
}

/// The project the current directory is inside, if any.
pub fn current_project(ctx: &Ctx) -> Option<Project> {
    match layout::locate(&ctx.root, &ctx.cwd) {
        Location::Task(task) => Some(task.project),
        Location::Project(project) => Some(project),
        Location::Root | Location::Outside => None,
    }
}

pub fn no_project(ctx: &Ctx, name: &str) -> anyhow::Error {
    anyhow!(
        "no project named {name} under {}{}",
        ctx.root.display(),
        list_projects(ctx)
    )
}

/// A trailing "projects: a, b" line for refusals, or how to get a first one.
pub fn list_projects(ctx: &Ctx) -> String {
    match layout::projects(&ctx.root) {
        Ok(ps) if !ps.is_empty() => format!(
            "\n  projects: {}",
            ps.iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => format!(
            "\n  no projects under {} yet; `{BIN} init <url>` lays one out",
            ctx.root.display()
        ),
    }
}

//! `sh [<project>] [<task>] [-- <command>...]`: a shell in the task's
//! worktree. Container entry belongs to projects that ship a compose file
//! and arrives with the stack engine; in this build it is always the host.

use anyhow::{anyhow, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::cli::{self, ShArgs};
use crate::manifest;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::ui;

pub fn run(ctx: &Ctx, args: ShArgs) -> Result<()> {
    if matches!(args.args.first().map(String::as_str), Some("-h" | "--help")) {
        return cli::print_help("sh");
    }
    let (names, rest) = cli::split_names(&args.args);
    let task = resolve::resolve(ctx, &names, "sh", ProjectAlone::OneTaskPrompt)?;
    if let Some(m) = manifest::load(&task.dir)? {
        ui::note(format!(
            "{} declares a {} stack; container entry arrives with the stack engine, so this is a host shell",
            task.label(),
            m.driver
        ));
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let (program, argv): (String, Vec<String>) = match rest.first() {
        None => {
            ui::step(format!(
                "host shell in {} ({})",
                task.label(),
                task.dir.display()
            ));
            (shell, Vec::new())
        }
        // `sh <task> -c '...'`: options belong to the shell.
        Some(first) if first.starts_with('-') => (shell, rest.clone()),
        Some(first) => (first.clone(), rest[1..].to_vec()),
    };
    let err = Command::new(&program)
        .args(&argv)
        .current_dir(&task.dir)
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .exec();
    Err(anyhow!("running {program}: {err}"))
}

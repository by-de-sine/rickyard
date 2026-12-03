//! `logs [<project>] [<task>] [-- args]`: the project's `logs` hook, else a
//! tail of `log/*.log` in the worktree (the launch log included).

use anyhow::{bail, Result};
use std::os::unix::process::CommandExt;

use crate::cli;
use crate::config::Paths;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::stack::{self, hooks};
use crate::ui;

pub fn run(paths: &Paths, ctx: &Ctx, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return cli::print_help("logs");
    }
    let (names, rest) = cli::split_names(raw);
    let task = resolve::resolve(ctx, &names, "logs", ProjectAlone::OneTaskPrompt)?;
    // A manifest that does not parse still leaves a launch log worth reading.
    let manifest = crate::manifest::load(&task.dir);
    if let Err(e) = &manifest {
        ui::note(format!("{e:#}; no logs hook, tailing log/*.log"));
    }
    if matches!(manifest, Ok(Some(_))) {
        let prepared = stack::prepare(paths, &task)?;
        let env = hooks::task_env(&prepared, &Default::default());
        if let Some(rc) = hooks::exec_replacing(&prepared, "logs", &rest, &env)? {
            std::process::exit(rc);
        }
    }
    let log_dir = task.dir.join("log");
    let mut files: Vec<_> = std::fs::read_dir(&log_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "log").unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    if files.is_empty() {
        bail!("{} has no log/*.log yet and no logs hook", task.label());
    }
    ui::step(format!(
        "tailing {} files in {}",
        files.len(),
        log_dir.display()
    ));
    let err = std::process::Command::new("tail")
        .arg("-n")
        .arg("50")
        .arg("-F")
        .args(&files)
        .exec();
    Err(anyhow::anyhow!("running tail: {err}"))
}

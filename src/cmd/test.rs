//! `test [<project>] [<task>] [-- args]`: the project's `test` hook. There
//! is no default: a project without the hook has no `test`.

use anyhow::{bail, Result};

use crate::cli;
use crate::config::Paths;
use crate::manifest;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::stack::{self, hooks};

pub fn run(paths: &Paths, ctx: &Ctx, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return cli::print_help("test");
    }
    let (names, rest) = cli::split_names(raw);
    let task = resolve::resolve(ctx, &names, "test", ProjectAlone::OneTaskPrompt)?;
    let prepared = stack::prepare(paths, &task)?;
    let env = hooks::task_env(&prepared, &Default::default());
    match hooks::exec_replacing(&prepared, "test", &rest, &env)? {
        Some(rc) => std::process::exit(rc),
        None => bail!(
            "{} has no {}/{}/test hook, so no `test` for this project",
            task.project.name,
            manifest::DIR,
            manifest::HOOKS
        ),
    }
}

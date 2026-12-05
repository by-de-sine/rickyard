//! `unreap [<project>] [<task>]`: take a shelved task back. Its worktree,
//! branch and volumes are as they were left; nothing else needs doing.

use anyhow::{bail, Result};

use crate::cli::NamesArgs;
use crate::config::Paths;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::shelf;
use crate::ui::{self, BIN};

pub fn run(paths: &Paths, ctx: &Ctx, args: NamesArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "unreap", ProjectAlone::OneTaskPrompt)?;
    if !shelf::take(paths, &task.project.name, &task.slug)? {
        bail!(
            "{} is not shelved; `{BIN} ls --all` shows what is",
            task.label()
        );
    }
    ui::step(format!(
        "{} is off the shelf: worktree, branch and volumes as they were left",
        task.label()
    ));
    ui::note(format!(
        "`{BIN} up {} {}` brings its stack back",
        task.project.name, task.slug
    ));
    Ok(())
}

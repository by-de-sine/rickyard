//! `which [<project>] [<task>]`: print `<project> <slug>` for the task the
//! names (or the directory you stand in) mean, by the same inference every
//! other verb uses, and fail the same way when they are ambiguous. For
//! scripts that keep their own records per task and should not reimplement
//! the inference.

use anyhow::Result;

use crate::cli::NamesArgs;
use crate::resolve::{self, Ctx, ProjectAlone};

pub fn run(ctx: &Ctx, args: NamesArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "which", ProjectAlone::OneTaskPrompt)?;
    println!("{} {}", task.project.name, task.slug);
    Ok(())
}

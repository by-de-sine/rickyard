//! `down [<project>] [<task>] [--destroy]`. `down` keeps volumes and the
//! port claim; `--destroy` drops volumes and the route record, never the
//! shared caches, never the worktree.

use anyhow::Result;

use crate::cli::DownArgs;
use crate::config::Paths;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::{stack, ui};

pub fn run(paths: &Paths, ctx: &Ctx, args: DownArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "down", ProjectAlone::OneTaskPrompt)?;
    let prepared = stack::prepare(paths, &task)?;
    ui::step(format!("taking {} down", task.label()));
    prepared.down(paths, args.destroy)?;
    ui::step(format!("{} is down", task.label()));
    Ok(())
}

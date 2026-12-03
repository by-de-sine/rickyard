//! `_worker <project> <slug> up`: the detached half of `up`. Claims the run
//! marker, narrates into the log (its stdout), records the verdict.

use anyhow::Result;

use crate::cli::WorkerArgs;
use crate::config::Paths;
use crate::resolve::{self, Ctx};
use crate::{launch, stack, ui};

pub fn run(paths: &Paths, ctx: &Ctx, args: WorkerArgs) -> Result<()> {
    let task = resolve::exact(ctx, &args.project, &args.slug)?;
    launch::write_pid(&task.dir)?;
    let result = match args.action.as_str() {
        "up" => stack::prepare(paths, &task).and_then(|p| p.up(paths)),
        other => Err(anyhow::anyhow!("unknown worker action {other}")),
    };
    let rc = match result {
        Ok(()) => 0,
        Err(e) => {
            ui::error(&e);
            1
        }
    };
    launch::write_done(&task.dir, rc)?;
    std::process::exit(rc);
}

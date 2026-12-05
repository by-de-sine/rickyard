//! `restart`: the project's `restart` hook when it has one, else `up`
//! again, which is why `up` has to be idempotent.

use anyhow::Result;

use crate::cli::{NamesArgs, UpArgs};
use crate::config::Paths;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::stack::{self, hooks};

pub fn run(paths: &Paths, ctx: &Ctx, args: NamesArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "restart", ProjectAlone::OneTaskPrompt)?;
    crate::shelf::unshelve(paths, &task)?;
    let prepared = stack::prepare(paths, &task)?;
    let env = hooks::task_env(&prepared, &Default::default());
    if let Some(rc) = hooks::exec_replacing(&prepared, "restart", &[], &env)? {
        std::process::exit(rc);
    }
    super::up::run(
        paths,
        ctx,
        UpArgs {
            names: vec![task.project.name.clone(), task.slug.clone()],
            detach: false,
        },
    )
}

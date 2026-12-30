//! `trust [<project>] [<task>] [--check]`: approve (or check) a worktree's
//! `.dev/` directory and compose files. `<project>` alone means its
//! integration worktree.

use anyhow::Result;

use crate::cli::TrustArgs;
use crate::config::Paths;
use crate::manifest;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::trust::{self, Status};
use crate::ui;

pub fn run(paths: &Paths, ctx: &Ctx, args: TrustArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "trust", ProjectAlone::Main)?;
    match trust::status(&paths.state, &task)? {
        Status::NoDev => {
            ui::step(format!(
                "{} has no {}/ directory; nothing to trust",
                task.label(),
                manifest::DIR
            ));
            Ok(())
        }
        Status::Trusted { items, inherited } if inherited.is_empty() => {
            ui::step(format!(
                "{}/ in {} is trusted ({} files)",
                manifest::DIR,
                task.label(),
                items.len()
            ));
            Ok(())
        }
        Status::Trusted { items, inherited } => {
            ui::step(format!(
                "{}/ in {} is trusted ({} files, {} the same as approved in another {} worktree):",
                manifest::DIR,
                task.label(),
                items.len(),
                inherited.len(),
                task.project.name
            ));
            for i in &inherited {
                ui::note(format!(
                    "{}  as in {}/{}",
                    i.name, task.project.name, i.from
                ));
            }
            if args.check {
                return Ok(());
            }
            // Asked to trust it: record approvals of its own, as for any
            // other worktree, so it no longer leans on the other's.
            let dir = trust::allow(&paths.state, &items)?;
            ui::step(format!(
                "recorded {} approvals in {}",
                items.len(),
                dir.display()
            ));
            Ok(())
        }
        Status::Untrusted { items, changes } => {
            if args.check {
                return Err(trust::refusal(&task, &changes));
            }
            ui::step(format!(
                "trusting {}/ in {} ({} files):",
                manifest::DIR,
                task.label(),
                items.len()
            ));
            for item in &items {
                ui::note(format!("{}  {}", item.name, &item.hash[..12]));
            }
            ui::note(format!("since the last trust: {}", changes.join(", ")));
            let dir = trust::allow(&paths.state, &items)?;
            ui::step(format!(
                "recorded {} approvals in {}",
                items.len(),
                dir.display()
            ));
            ui::note("hooks, `run` lines and compose files now run as you; there is no sandbox, this approval is the boundary");
            Ok(())
        }
    }
}

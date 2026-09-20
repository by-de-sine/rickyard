//! `trust [<project>] [<task>] [--check]`: record (or check) a worktree's
//! `.dev/` directory. `<project>` alone means its integration worktree.

use anyhow::Result;

use crate::cli::TrustArgs;
use crate::config::Paths;
use crate::manifest;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::trust::{self, Status};
use crate::ui;

pub fn run(paths: &Paths, ctx: &Ctx, args: TrustArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "trust", ProjectAlone::Main)?;
    match trust::status(&paths.state, &task.project.name, &task.dir)? {
        Status::NoDev => {
            ui::step(format!(
                "{} has no {}/ directory; nothing to trust",
                task.label(),
                manifest::DIR
            ));
            Ok(())
        }
        Status::Trusted(snap) => {
            ui::step(format!(
                "{}/ in {} is trusted ({} files, {})",
                manifest::DIR,
                task.label(),
                snap.files.len(),
                snap.hash
            ));
            Ok(())
        }
        Status::Untrusted { snapshot, changes } => {
            if args.check {
                return Err(trust::refusal(&task, &changes));
            }
            ui::step(format!(
                "trusting {}/ in {} ({} files):",
                manifest::DIR,
                task.label(),
                snapshot.files.len()
            ));
            for (path, digest) in &snapshot.files {
                let short: String = digest
                    .rsplit(':')
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(12)
                    .collect();
                ui::note(format!("{path}  {short}"));
            }
            ui::note(format!("since the last trust: {}", changes.join(", ")));
            let path = trust::record(&paths.state, &task.project.name, &snapshot)?;
            ui::step(format!("recorded {} in {}", snapshot.hash, path.display()));
            ui::note("hooks and `run` lines in it now execute as you; there is no sandbox, this record is the boundary");
            Ok(())
        }
    }
}

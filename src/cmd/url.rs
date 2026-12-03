//! `url [<project>] [<task>]`: one task's preview, or every live preview,
//! narrowed to the project you stand in.

use anyhow::{bail, Result};

use crate::cli::NamesArgs;
use crate::config::Paths;
use crate::layout::{self, Location};
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::ui::{self, BIN};
use crate::{router, routes};

pub fn run(paths: &Paths, ctx: &Ctx, args: NamesArgs) -> Result<()> {
    let stacks = paths.stacks_dir();
    let standing = layout::locate(&ctx.root, &ctx.cwd);
    let one = if args.names.is_empty() {
        match standing {
            Location::Task(ref t) if !t.is_integration() => Some(t.clone()),
            _ => None,
        }
    } else {
        Some(resolve::resolve(
            ctx,
            &args.names,
            "url",
            ProjectAlone::OneTaskPrompt,
        )?)
    };
    if let Some(task) = one {
        let Some(record) = routes::read(&stacks, &task.project.name, &task.slug) else {
            bail!(
                "{} has published no preview; `{BIN} up {} {}` brings it up",
                task.label(),
                task.project.name,
                task.slug
            );
        };
        for (host, port) in &record.entries {
            let url = router::url(paths, host);
            let state = if routes::port_answers(*port) {
                "up"
            } else {
                "down"
            };
            println!("{url}");
            ui::note(format!("{host} -> :{port} {state}"));
        }
        return Ok(());
    }
    let narrow = match standing {
        Location::Task(t) => Some(t.project.name),
        Location::Project(p) => Some(p.name),
        _ => None,
    };
    let records: Vec<_> = routes::list(&stacks)
        .into_iter()
        .filter(|r| narrow.as_deref().is_none_or(|n| n == r.project))
        .collect();
    if records.is_empty() {
        ui::step(match narrow {
            Some(p) => format!("no previews published for {p}"),
            None => "no previews published".to_string(),
        });
        return Ok(());
    }
    for r in &records {
        if let Some((host, port)) = r.preview() {
            let state = if routes::port_answers(*port) {
                "up"
            } else {
                "down"
            };
            println!(
                "{:<24} {:<5} {}",
                format!("{}/{}", r.project, r.slug),
                state,
                router::url(paths, host)
            );
        }
    }
    Ok(())
}

//! `url [<project>] [<task>]`: one task's preview, or every live preview,
//! narrowed to the project you stand in.

use anyhow::{bail, Result};

use crate::cli::UrlArgs;
use crate::config::Paths;
use crate::layout::{self, Location};
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::ui::{self, BIN};
use crate::{router, routes};

pub fn run(paths: &Paths, ctx: &Ctx, args: UrlArgs) -> Result<()> {
    let stacks = paths.stacks_dir();
    let standing = layout::locate(&ctx.root, &ctx.cwd);
    let one = if args.all {
        None
    } else if args.names.is_empty() {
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
    let narrow = if args.all {
        None
    } else {
        match standing {
            Location::Task(t) => Some(t.project.name),
            Location::Project(p) => Some(p.name),
            _ => None,
        }
    };
    let everything = routes::list(&stacks);
    let elsewhere = everything
        .iter()
        .filter(|r| narrow.as_deref().is_some_and(|n| n != r.project))
        .count();
    let records: Vec<_> = everything
        .into_iter()
        .filter(|r| narrow.as_deref().is_none_or(|n| n == r.project))
        .collect();
    if records.is_empty() {
        ui::step(match &narrow {
            Some(p) => format!("no previews published for {p}"),
            None => "no previews published".to_string(),
        });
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
    if let (Some(p), true) = (&narrow, elsewhere > 0) {
        ui::note(format!(
            "{p} only: {elsewhere} more in other projects; `{BIN} url --all`"
        ));
    }
    Ok(())
}

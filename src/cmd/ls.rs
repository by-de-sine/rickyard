//! `ls [project] [--json] [--no-fetch]`: every task, its lifecycle word,
//! its PR and what needs attention. The JSON document is `format: 1`,
//! additive-only, so a page can be written against it.

use anyhow::{anyhow, Result};
use serde::Serialize;

use crate::cli::LsArgs;
use crate::config::Paths;
use crate::layout;
use crate::lifecycle::{self, Row};
use crate::ui::{self, BIN};

#[derive(Serialize)]
struct Document<'a> {
    format: u32,
    root: String,
    tasks: &'a [Row],
}

pub fn run(paths: &Paths, args: LsArgs) -> Result<()> {
    let projects = match &args.project {
        Some(name) => vec![layout::project(&paths.root, name)
            .ok_or_else(|| anyhow!("no project named {name} under {}", paths.root.display()))?],
        None => layout::projects(&paths.root)?,
    };
    let rows = lifecycle::scan(
        paths,
        &projects,
        &lifecycle::Options {
            fetch: !args.no_fetch,
            annotate: true,
            empty_after: None,
        },
    )?;
    // The document keeps every task, with `shelved` on the ones put away, so
    // a page can choose; the table hides them unless asked.
    if args.json {
        let doc = Document {
            format: 1,
            root: paths.root.to_string_lossy().into_owned(),
            tasks: &rows,
        };
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    if rows.is_empty() {
        ui::step(format!(
            "no tasks under {}; `{BIN} task <project> <slug>` starts one",
            paths.root.display()
        ));
        return Ok(());
    }
    let away = rows.iter().filter(|r| r.shelved.is_some()).count();
    let shown: Vec<Row> = rows
        .iter()
        .filter(|r| args.all || r.shelved.is_none())
        .cloned()
        .collect();
    if shown.is_empty() {
        ui::step(format!(
            "every task is shelved; `{BIN} ls --all` shows them"
        ));
        return Ok(());
    }
    print_table(&shown);
    if away > 0 && !args.all {
        ui::step(format!(
            "{away} shelved (`{BIN} ls --all` shows them, `{BIN} unreap` takes one back)"
        ));
    }
    Ok(())
}

fn print_table(rows: &[Row]) {
    let annotated = rows.iter().any(|r| r.annotation.is_some());
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let mut c = vec![
                r.project.clone(),
                r.task.clone(),
                r.branch.clone().unwrap_or_else(|| "-".to_string()),
                r.state.word().to_string(),
                r.pr.as_ref()
                    .map(|p| format!("#{}", p.number))
                    .unwrap_or_else(|| "-".to_string()),
                r.preview
                    .as_ref()
                    .map(|p| if p.up { "up" } else { "down" }.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                {
                    let mut flags = r.flags.clone();
                    if let Some(s) = &r.shelved {
                        flags.push(format!("shelved {}d", s.days));
                    }
                    flags.join(",")
                },
            ];
            if annotated {
                c.push(r.annotation.clone().unwrap_or_default());
            }
            c
        })
        .collect();
    let mut header = vec![
        "PROJECT", "TASK", "BRANCH", "STATE", "PR", "PREVIEW", "FLAGS",
    ];
    if annotated {
        header.push("NOTE");
    }
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for row in &cells {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    let line = |cols: Vec<&str>| {
        let mut out = String::new();
        let last = cols.len() - 1;
        for (i, col) in cols.iter().enumerate() {
            if i == last {
                out.push_str(col);
            } else {
                out.push_str(&format!("{:<w$}  ", col, w = widths[i]));
            }
        }
        out.trim_end().to_string()
    };
    println!("{}", line(header.clone()));
    for row in &cells {
        println!("{}", line(row.iter().map(String::as_str).collect()));
    }
}

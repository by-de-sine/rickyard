//! `ls [project] [--json] [--fetch]`: every task with its git signals. The
//! lifecycle words (merged, review, ...) need a forge and arrive with it;
//! what is here is what git alone can say.

use anyhow::Result;
use serde::Serialize;

use crate::cli::LsArgs;
use crate::config::Paths;
use crate::ui::{self, BIN};
use crate::{git, layout};

/// `ls --json` document. `format` only ever goes up, and fields are only
/// ever added, so a page written against it keeps working.
#[derive(Serialize)]
struct Document {
    format: u32,
    root: String,
    tasks: Vec<Row>,
}

#[derive(Serialize)]
struct Row {
    project: String,
    task: String,
    worktree: String,
    /// `null` when HEAD is detached.
    branch: Option<String>,
    head: String,
    /// What ahead/behind count against: `origin/<default>`, or the local default without a remote.
    base: Option<String>,
    dirty: bool,
    ahead: Option<u32>,
    behind: Option<u32>,
    signals: Vec<String>,
}

pub fn run(paths: &Paths, args: LsArgs) -> Result<()> {
    let projects = match &args.project {
        Some(name) => vec![layout::project(&paths.root, name).ok_or_else(|| {
            anyhow::anyhow!("no project named {name} under {}", paths.root.display())
        })?],
        None => layout::projects(&paths.root)?,
    };
    let mut rows = Vec::new();
    for project in &projects {
        let bare = project.bare();
        let has_origin = git::has_remote(&bare, "origin");
        let default =
            git::remote_default_branch(&bare).or_else(|| git::local_default_branch(&bare));
        if args.fetch && has_origin {
            if let Some(d) = &default {
                if let Err(e) = git::run(&bare, &["fetch", "-q", "origin", d]) {
                    ui::note(format!("{}: fetch failed ({e})", project.name));
                }
            }
        }
        let base = default.map(|d| {
            let remote = format!("origin/{d}");
            if has_origin && git::commit_exists(&bare, &remote) {
                remote
            } else {
                d
            }
        });
        for task in project.tasks()? {
            let branch = git::head_branch(&task.dir);
            let head = git::head_short(&task.dir).unwrap_or_default();
            let dirty = git::is_dirty(&task.dir).unwrap_or(false);
            let counts = base
                .as_deref()
                .and_then(|b| git::ahead_behind(&task.dir, b));
            let mut signals = Vec::new();
            if !has_origin {
                signals.push("no-origin".to_string());
            }
            match &branch {
                None => signals.push("detached".to_string()),
                Some(b) if b != &task.slug => signals.push(format!("branch:{b}")),
                Some(_) => {}
            }
            if dirty {
                signals.push("dirty".to_string());
            }
            if let Some((ahead, behind)) = counts {
                if ahead > 0 {
                    signals.push(format!("ahead {ahead}"));
                }
                if behind > 0 {
                    signals.push(format!("behind {behind}"));
                }
                if ahead == 0 && !dirty {
                    signals.push("empty".to_string());
                }
            }
            rows.push(Row {
                project: project.name.clone(),
                task: task.slug.clone(),
                worktree: task.dir.to_string_lossy().into_owned(),
                branch,
                head,
                base: base.clone(),
                dirty,
                ahead: counts.map(|c| c.0),
                behind: counts.map(|c| c.1),
                signals,
            });
        }
    }
    if args.json {
        let doc = Document {
            format: 1,
            root: paths.root.to_string_lossy().into_owned(),
            tasks: rows,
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
    print_table(&rows);
    Ok(())
}

fn print_table(rows: &[Row]) {
    let cells: Vec<[String; 5]> = rows
        .iter()
        .map(|r| {
            [
                r.project.clone(),
                r.task.clone(),
                r.branch.clone().unwrap_or_else(|| "-".to_string()),
                r.head.clone(),
                r.signals.join(", "),
            ]
        })
        .collect();
    let header = ["PROJECT", "TASK", "BRANCH", "HEAD", "SIGNALS"];
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for row in &cells {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    let line = |cols: [&str; 5]| {
        let mut out = String::new();
        for (i, col) in cols.iter().enumerate() {
            if i == 4 {
                out.push_str(col);
            } else {
                out.push_str(&format!("{:<w$}  ", col, w = widths[i]));
            }
        }
        out.trim_end().to_string()
    };
    println!("{}", line(header));
    for row in &cells {
        println!("{}", line([&row[0], &row[1], &row[2], &row[3], &row[4]]));
    }
}

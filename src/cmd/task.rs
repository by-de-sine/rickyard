//! `task [<project>] <slug>`: a worktree on a branch named after the task:
//! an existing branch, local or on origin, as it is, and otherwise one cut
//! from the fetched remote tip with `--no-track`. The one verb that never
//! scans other projects for a slug, because it can create, and a worktree
//! created in the wrong project is a branch in the wrong repository.

use anyhow::{anyhow, bail, Context, Result};

use crate::cli::{TaskArgs, UpArgs};
use crate::config::Paths;
use crate::layout::{self, Project, Task, RESERVED};
use crate::resolve::{self, Ctx};
use crate::ui::{self, BIN};
use crate::{git, manifest, trust};

pub fn run(paths: &Paths, ctx: &Ctx, args: TaskArgs) -> Result<()> {
    let (project, slug) = match args.names.as_slice() {
        [pname, slug] => {
            let project =
                layout::project(&ctx.root, pname).ok_or_else(|| resolve::no_project(ctx, pname))?;
            (project, slug.clone())
        }
        [one] => match resolve::current_project(ctx) {
            Some(project) => (project, one.clone()),
            None if layout::project(&ctx.root, one).is_some() => {
                bail!("say which task: `{BIN} task {one} <slug>`")
            }
            None => bail!(
                "not inside a project, and `task` never guesses one (a worktree in the wrong \
                 project is a branch in the wrong repository); say `{BIN} task <project> {one}`{}",
                resolve::list_projects(ctx)
            ),
        },
        _ => bail!("say `{BIN} task <project> <slug>`"),
    };
    layout::validate_slug(&slug)?;
    if RESERVED.contains(&slug.as_str()) {
        bail!("{slug} is the integration worktree, never a task; pick another slug");
    }

    // The branch is the slug unless --branch names another: a pull request
    // someone else opened is on `fix/their-name`, and a slug cannot hold a `/`.
    let asked = args.branch.clone();
    let branch = asked.clone().unwrap_or_else(|| slug.clone());
    if asked.is_some()
        && git::run(&project.bare(), &["check-ref-format", "--branch", &branch]).is_err()
    {
        bail!("{branch:?} is not a usable branch name");
    }
    let dir = project.task_dir(&slug);
    let bare = project.bare();
    let from = if let Some(existing) = project.task(&slug) {
        ui::step(format!(
            "{} already exists; nothing to create",
            existing.label()
        ));
        if let Some(b) = &asked {
            if git::head_branch(&existing.dir).as_deref() != Some(b.as_str()) {
                ui::note(format!(
                    "{} is not on branch {b}; --branch only applies when the task is created",
                    existing.label()
                ));
            }
        }
        "existing worktree".to_string()
    } else if dir.exists() {
        bail!(
            "{} exists but is not a worktree; move it aside",
            dir.display()
        );
    } else if git::branch_exists(&bare, &branch) {
        ui::step(format!(
            "branch {branch} already exists; checking it out as is (not rebranched)"
        ));
        git::run(&bare, &["worktree", "add", &dir.to_string_lossy(), &branch])?;
        format!("existing branch {branch}")
    } else {
        let start = start_point(&project, &branch)?;
        if start.resume.is_none() {
            if let Some(b) = &asked {
                bail!("no branch {b} here or on origin; drop --branch to start new work");
            }
        }
        if let Some(remote) = &start.resume {
            ui::step(format!(
                "branch {branch} exists on origin; checking it out, tracking {remote}"
            ));
            git::run(
                &bare,
                &[
                    "worktree",
                    "add",
                    "--track",
                    "-b",
                    &branch,
                    &dir.to_string_lossy(),
                    remote,
                ],
            )?;
        } else {
            ui::step(format!("branching {branch} from {}", start.describe));
            git::run(
                &bare,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    &branch,
                    &dir.to_string_lossy(),
                    &start.rev,
                ],
            )?;
        }
        start.describe
    };
    let task = project
        .task(&slug)
        .ok_or_else(|| anyhow!("{} was not created as a worktree", dir.display()))?;
    crate::shelf::unshelve(paths, &task)?;
    let ready = summary(paths, &task, &from)
        .with_context(|| format!("the worktree is ready at {}", task.dir.display()));
    carry_on(paths, ctx, &args, &task, ready)
}

/// What `task` does once the worktree is there: the stack, then a shell in
/// it. Both are off unless asked for, by flag or in `[task]`. `ready` is how
/// the summary went: a manifest it could not read is a stack that cannot
/// start, and is answered the same way.
fn carry_on(
    paths: &Paths,
    ctx: &Ctx,
    args: &TaskArgs,
    task: &Task,
    ready: Result<()>,
) -> Result<()> {
    let want_up = args.up || (paths.user.task.up && !args.no_up);
    // a shell asked for by name is given; one from the config is for a
    // person at a terminal, and a script calling `task` must get its prompt back
    let want_shell =
        args.shell || (paths.user.task.shell && !args.no_shell && crate::term::interactive());
    let launched = if ready.is_err() || !want_up {
        ready
    } else if manifest::path(&task.dir).is_file() {
        super::up::run(
            paths,
            ctx,
            UpArgs {
                names: vec![task.project.name.clone(), task.slug.clone()],
                detach: false,
            },
        )
    } else {
        if args.up {
            ui::note(format!("{} has no stack to bring up", task.project.name));
        }
        Ok(())
    };
    if !want_shell {
        return launched;
    }
    // a stack that did not start is what the shell is wanted for
    if let Err(e) = &launched {
        ui::error(e);
        ui::note(format!(
            "the stack is not up; `{BIN} up` here once that is fixed"
        ));
    }
    super::sh::host_shell(task, &[], &[])
}

struct Start {
    rev: String,
    describe: String,
    /// `origin/<slug>`, when somebody has already pushed that branch.
    resume: Option<String>,
}

/// Fetch, then `origin/<slug>` if there is one, else the remote's default
/// branch tip. With no origin at all, the local HEAD branch, and say so.
fn start_point(project: &Project, slug: &str) -> Result<Start> {
    let bare = project.bare();
    if !git::has_remote(&bare, "origin") {
        let local = git::local_default_branch(&bare).ok_or_else(|| {
            anyhow!(
                "{} has no origin remote and no HEAD branch to start from",
                project.name
            )
        })?;
        let sha = git::run(&bare, &["rev-parse", "--short", &local])?;
        ui::step(format!(
            "{} has no origin remote; starting from local {local} at {sha}",
            project.name
        ));
        return Ok(Start {
            rev: local.clone(),
            describe: format!("local {local} (no origin remote)"),
            resume: None,
        });
    }
    ui::step("fetching origin");
    if let Err(e) = git::run(&bare, &["fetch", "-q", "origin"]) {
        ui::note(format!(
            "fetch failed ({e}); using the last-fetched origin tip"
        ));
    }
    let remote = format!("origin/{slug}");
    if git::commit_exists(&bare, &format!("refs/remotes/{remote}")) {
        return Ok(Start {
            describe: format!("{remote} (fetched)"),
            rev: remote.clone(),
            resume: Some(remote),
        });
    }
    let base = git::remote_default_branch(&bare)
        .or_else(|| git::local_default_branch(&bare))
        .ok_or_else(|| anyhow!("could not tell the default branch of {}", project.name))?;
    let rev = format!("origin/{base}");
    if !git::commit_exists(&bare, &rev) {
        bail!(
            "{rev} does not exist in {}; has origin ever been fetched?",
            bare.display()
        );
    }
    Ok(Start {
        describe: format!("{rev} (fetched)"),
        rev,
        resume: None,
    })
}

fn summary(paths: &Paths, task: &Task, from: &str) -> Result<()> {
    let branch = git::head_branch(&task.dir).unwrap_or_else(|| "(detached)".to_string());
    let head = git::head_short(&task.dir)?;
    let stack = match manifest::load(&task.dir)? {
        Some(m) => format!(
            "{} driver ({}/{}); `{BIN} up {} {}` brings it up",
            match m.stack.driver {
                crate::manifest::Driver::Compose => "compose",
                crate::manifest::Driver::Script => "script",
            },
            manifest::DIR,
            manifest::FILE,
            task.project.name,
            task.slug
        ),
        None => format!("none (no {}/{})", manifest::DIR, manifest::FILE),
    };
    let trust = match trust::status(&paths.state, task)? {
        trust::Status::NoDev => format!("n/a (no {}/ directory)", manifest::DIR),
        trust::Status::Trusted { inherited, .. } if !inherited.is_empty() => {
            let from: std::collections::BTreeSet<_> =
                inherited.iter().map(|i| i.from.as_str()).collect();
            let from: Vec<_> = from
                .into_iter()
                .map(|slug| format!("{}/{slug}", task.project.name))
                .collect();
            format!("ok (same as approved in {})", from.join(", "))
        }
        trust::Status::Trusted { .. } => "ok".to_string(),
        trust::Status::Untrusted { changes, .. } => format!(
            "untrusted ({}); review {}/ then `{}`",
            changes.join(", "),
            manifest::DIR,
            trust::trust_command(task)
        ),
    };
    println!("==> task ready");
    println!("    project   {}", task.project.name);
    println!("    task      {}", task.slug);
    println!("    branch    {branch} @ {head} (from {from})");
    println!("    worktree  {}", task.dir.display());
    println!("    stack     {stack}");
    println!("    trust     {trust}");
    println!(
        "    next      cd {}",
        shell_words::quote(&task.dir.to_string_lossy())
    );
    Ok(())
}

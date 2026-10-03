//! `sh [<project>] [<task>] [-- <command>...]`: the task's app container
//! when the project runs a compose stack, the host otherwise, and it says
//! which. Waits for a launch in progress the same way `up` does instead of
//! refusing. `container exists` is true in any state, so the state decides:
//! `running` proceeds; `created` names the down-and-up cure; anything else
//! names `up`. `-it` only when there is a terminal; `-i` alone otherwise, so
//! piping works in both directions.

use anyhow::{anyhow, bail, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::cli;
use crate::config::Paths;
use crate::layout::Task;
use crate::manifest::{self, Driver};
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::runtime::ExecIo;
use crate::stack::{self, compose, hooks};
use crate::ui::{self, BIN};
use crate::{launch, trust};

pub fn run(paths: &Paths, ctx: &Ctx, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return cli::print_help("sh");
    }
    let (names, rest) = cli::split_names(raw);
    let task = resolve::resolve(ctx, &names, "sh", ProjectAlone::OneTaskPrompt)?;
    wait_for_launch(&task)?;
    if manifest::path(&task.dir).is_file() {
        if let trust::Status::Untrusted { changes, .. } =
            trust::status(&paths.state, &task.project.name, &task.dir)?
        {
            return Err(trust::refusal(&task, &changes));
        }
        let prepared = stack::prepare(paths, &task)?;
        if prepared.manifest.stack.driver == Driver::Compose {
            return enter_container(&prepared, &rest);
        }
        ui::note(format!(
            "{} runs a script stack (a host process), so this is a host shell",
            task.label()
        ));
    }
    host_shell(&task, &rest)
}

/// `agent` and `sh` wait the same way as `up`, and name what was left behind.
pub fn wait_for_launch(task: &Task) -> Result<()> {
    if launch::in_progress(&task.dir).is_none() {
        return Ok(());
    }
    ui::step(format!("{} is still coming up; waiting", task.label()));
    match launch::watch(task)? {
        launch::Outcome::Done(0) => Ok(()),
        launch::Outcome::Done(rc) => bail!(
            "{} failed to come up (rc={rc}); see {}",
            task.label(),
            launch::log_path(&task.dir).display()
        ),
        launch::Outcome::Quit => bail!("not entering {} while it is still coming up", task.label()),
    }
}

fn enter_container(p: &stack::Prepared, rest: &[String]) -> Result<()> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    let task = &p.task;
    let Some(id) = runtime.container_id(&p.name, &p.manifest.stack.app) else {
        bail!(
            "{} has no {} container; `{BIN} up {} {}` brings the stack up",
            task.label(),
            p.manifest.stack.app,
            task.project.name,
            task.slug
        );
    };
    match runtime.state(&id).as_deref() {
        Some("running") => {}
        Some("created") => bail!(
            "{}'s {} container is created but not running (a rootless podman wedge); \
             `{BIN} down {p} {s}` then `{BIN} up {p} {s}` clears it",
            task.label(),
            p.manifest.stack.app,
            p = task.project.name,
            s = task.slug
        ),
        other => bail!(
            "{}'s {} container is {}; `{BIN} up {} {}` brings the stack up",
            task.label(),
            p.manifest.stack.app,
            other.unwrap_or("gone"),
            task.project.name,
            task.slug
        ),
    }
    let argv: Vec<String> = if rest.is_empty() {
        ui::step(format!(
            "shell in {}'s {} container ({})",
            task.label(),
            p.manifest.stack.app,
            &id[..id.len().min(12)]
        ));
        vec!["sh".to_string()]
    } else if rest[0].starts_with('-') {
        let mut v = compose::sh_c("");
        v.pop();
        v.extend(rest.iter().cloned());
        v
    } else {
        rest.to_vec()
    };
    let env = hooks::task_env(p, &Default::default());
    let err = runtime
        .exec(
            &id,
            ExecIo::for_user(),
            &p.manifest.stack.workdir,
            &env,
            &argv,
        )
        .exec();
    Err(anyhow!("running {} exec: {err}", runtime.kind.bin()))
}

fn host_shell(task: &Task, rest: &[String]) -> Result<()> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let (program, argv): (String, Vec<String>) = match rest.first() {
        None => {
            ui::step(format!(
                "host shell in {} ({})",
                task.label(),
                task.dir.display()
            ));
            (shell, Vec::new())
        }
        // `sh <task> -c '...'`: options belong to the shell.
        Some(first) if first.starts_with('-') => (shell, rest.to_vec()),
        Some(first) => (first.clone(), rest[1..].to_vec()),
    };
    let err = Command::new(&program)
        .args(&argv)
        .current_dir(&task.dir)
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir)
        .exec();
    Err(anyhow!("running {program}: {err}"))
}

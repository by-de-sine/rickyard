//! `sh [<project>] [<task>] [-- <command>...]`: the task's app container
//! when the project runs a compose stack, the host otherwise, and it says
//! which. Waits for a launch in progress the same way `up` does instead of
//! refusing. `container exists` is true in any state, so the state decides:
//! `running` proceeds; `created` names the down-and-up cure; anything else
//! names `up`. `-it` only when there is a terminal; `-i` alone otherwise, so
//! piping works in both directions. Either way the session gets the
//! project's secrets, read fresh from their sources.

use anyhow::{anyhow, bail, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::cli;
use crate::config::Paths;
use crate::layout::Task;
use crate::manifest::{self, Driver};
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::runtime::ExecIo;
use crate::stack::{self, hooks};
use crate::ui;
use crate::{launch, secrets, trust};

pub fn run(paths: &Paths, ctx: &Ctx, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return cli::print_help("sh");
    }
    let (names, rest) = cli::split_names(raw);
    let task = resolve::resolve(ctx, &names, "sh", ProjectAlone::OneTaskPrompt)?;
    crate::shelf::unshelve(paths, &task)?;
    wait_for_launch(&task)?;
    if manifest::path(&task.dir).is_file() {
        if let trust::Status::Untrusted { changes, .. } = trust::status(&paths.state, &task.dir)? {
            return Err(trust::refusal(&task, &changes));
        }
        let prepared = stack::prepare(paths, &task)?;
        if prepared.manifest.stack.driver == Driver::Compose {
            let secrets = secrets::for_session(paths, &task.project.name)?;
            return enter_container(paths, &prepared, &secrets, &rest);
        }
        ui::note(format!(
            "{} runs a script stack (a host process), so this is a host shell",
            task.label()
        ));
    }
    let secrets = secrets::for_session(paths, &task.project.name)?;
    host_shell(&task, &secrets, &rest)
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

fn enter_container(
    paths: &Paths,
    p: &stack::Prepared,
    secrets: &[(String, String)],
    rest: &[String],
) -> Result<()> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    let task = &p.task;
    let id = super::enter::running_app(paths, p)?;
    let carried = super::enter::carry_in(paths, p, &id, None);
    let argv: Vec<String> = if rest.is_empty() {
        ui::step(format!(
            "shell in {}'s {} container ({})",
            task.label(),
            p.manifest.stack.app,
            &id[..id.len().min(12)]
        ));
        vec!["sh".to_string()]
    } else if rest[0].starts_with('-') {
        let mut v = vec!["sh".to_string()];
        v.extend(rest.iter().cloned());
        v
    } else {
        rest.to_vec()
    };
    let mut env = hooks::task_env(p, &Default::default());
    env.extend(secrets.iter().cloned());
    env.extend(carried.env);
    // what the user carries in is first on PATH, as it is for the agent
    let argv = if crate::carry::entries(paths, &task.project.name).is_empty() {
        argv
    } else {
        let mut v = vec![
            "sh".to_string(),
            "-c".to_string(),
            super::enter::with_carry_path(carried.platform.as_ref()),
            "sh".to_string(),
        ];
        v.extend(argv);
        v
    };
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

fn host_shell(task: &Task, secrets: &[(String, String)], rest: &[String]) -> Result<()> {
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
        .envs(secrets.iter().map(|(k, v)| (k, v)))
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir)
        .exec();
    Err(anyhow!("running {program}: {err}"))
}

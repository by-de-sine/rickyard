//! `agent [<project>] [<task>] [-- args]`: the configured agent, in the
//! task's app container when the project runs a compose stack, on the
//! host otherwise, and it says which. The rest of the line passes through
//! (`agent 404 --resume`).

use anyhow::{anyhow, bail, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::agent::{self, Carried};
use crate::cli;
use crate::config::Paths;
use crate::layout::Task;
use crate::manifest::{self, Driver};
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::runtime::ExecIo;
use crate::stack::{self, hooks};
use crate::trust;
use crate::ui::{self, BIN};

pub fn run(paths: &Paths, ctx: &Ctx, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return cli::print_help("agent");
    }
    let (names, rest) = cli::split_names(raw);
    let agent = agent::resolve(&paths.user.agent)?;
    let task = resolve::resolve(ctx, &names, "agent", ProjectAlone::OneTaskPrompt)?;
    crate::shelf::unshelve(paths, &task)?;
    super::sh::wait_for_launch(&task)?;
    if manifest::path(&task.dir).is_file() {
        if let trust::Status::Untrusted { changes, .. } = trust::status(&paths.state, &task.dir)? {
            return Err(trust::refusal(&task, &changes));
        }
        let prepared = stack::prepare(paths, &task)?;
        if prepared.manifest.stack.driver == Driver::Compose {
            return in_container(paths, &prepared, &agent, &rest);
        }
    }
    on_host(&task, &agent, &rest)
}

fn in_container(
    paths: &Paths,
    p: &stack::Prepared,
    agent: &agent::Agent,
    rest: &[String],
) -> Result<()> {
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
    let carried = agent::carry(paths, agent, runtime, &id)?;
    let _ = agent::carry_self(paths);
    ui::step(format!(
        "{} in {}'s {} container ({})",
        agent.command,
        task.label(),
        p.manifest.stack.app,
        &id[..id.len().min(12)]
    ));
    let mut env = hooks::task_env(p, &Default::default());
    for (k, v) in &agent.env {
        env.push((k.clone(), v.clone()));
    }
    // the container's clock zone is the host's, unless the agent's env says otherwise
    if !agent.env.contains_key("TZ") {
        if let Some(tz) = agent::host_tz() {
            env.push(("TZ".to_string(), tz));
        }
    }
    if let Some(home) = dirs::home_dir() {
        // the agent's config is mounted at its host path; make that home inside too
        env.push(("HOME".to_string(), home.to_string_lossy().into_owned()));
    }
    let path_prefix = match carried {
        Carried::Ready => format!("{}:", agent::CARRY_MOUNT),
        Carried::Skipped => String::new(),
    };
    // A command with a `/` is never looked up on PATH, so when the carried copy
    // is in place name it outright; the host path may not exist in here.
    let program = match (carried, agent.command.rsplit_once('/')) {
        (Carried::Ready, Some((_, name))) if !name.is_empty() => {
            format!("{}/{name}", agent::CARRY_MOUNT)
        }
        _ => agent.command.clone(),
    };
    let mut argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("export PATH=\"{path_prefix}$PATH\"; exec \"$@\""),
        "sh".to_string(),
        program,
    ];
    argv.extend(agent.args.iter().chain(rest).cloned());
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

fn on_host(task: &Task, agent: &agent::Agent, rest: &[String]) -> Result<()> {
    ui::step(format!(
        "{} on the host in {} ({})",
        agent.command,
        task.label(),
        task.dir.display()
    ));
    let mut cmd = Command::new(&agent.command);
    cmd.args(&agent.args)
        .args(rest)
        .current_dir(&task.dir)
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir);
    for (k, v) in &agent.env {
        cmd.env(k, v);
    }
    let err = cmd.exec();
    Err(anyhow!("running {}: {err}", agent.command))
}

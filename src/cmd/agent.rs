//! `agent [<project>] [<task>] [-- args]`: the default agent, and
//! `<name> [<project>] [<task>] [-- args]`: the one of that name, in the
//! task's app container when the project runs a compose stack, on the
//! host otherwise, and it says which. The rest of the line passes through
//! (`agent fix-login --resume`). Either way it gets the project's secrets, read
//! fresh from their sources.

use anyhow::{anyhow, Result};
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
use crate::ui::{self, BIN};
use crate::{secrets, trust};

/// `name` is the agent asked for by name; without one, the default starts.
pub fn run(paths: &Paths, ctx: &Ctx, name: Option<&str>, raw: &[String]) -> Result<()> {
    if cli::wants_help(raw) {
        return match name {
            Some(name) => cli::print_agent_help(name),
            None => cli::print_help("agent"),
        };
    }
    let (names, rest) = cli::split_names(raw);
    let word = name.map_or("agent".to_string(), cli::agent_word);
    let task = resolve::resolve(ctx, &names, &word, ProjectAlone::OneTaskPrompt)?;
    // the project's own settings sit on the shared ones
    let (picked, agent) = agent::pick(paths, &task.project.name, name)?;
    if name.is_none() && picked != "agent" {
        cli::note_hidden(paths, "agent");
    }
    if let Some(stray) = agent::stray(paths, &task.project.name) {
        ui::note(stray);
    }
    crate::shelf::unshelve(paths, &task)?;
    super::sh::wait_for_launch(&task)?;
    if manifest::path(&task.dir).is_file() {
        if let trust::Status::Untrusted { changes, .. } = trust::status(&paths.state, &task)? {
            return Err(trust::refusal(&task, &changes));
        }
        let prepared = stack::prepare(paths, &task)?;
        if prepared.manifest.stack.driver == Driver::Compose {
            let secrets = secrets::for_session(paths, &task.project.name)?;
            return in_container(paths, &prepared, &agent, &secrets, &rest);
        }
    }
    let secrets = secrets::for_session(paths, &task.project.name)?;
    on_host(&task, &agent, &secrets, &rest)
}

fn in_container(
    paths: &Paths,
    p: &stack::Prepared,
    agent: &agent::Agent,
    secrets: &[(String, String)],
    rest: &[String],
) -> Result<()> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    let task = &p.task;
    let id = super::enter::running_app(paths, p)?;
    let missing = stack::overlay::missing(p, paths, agent);
    if !missing.is_empty() {
        ui::note(format!(
            "this stack came up without {}, which {} uses; `{BIN} up {} {}` mounts it, \
             in a new container",
            missing.join(", "),
            agent.command,
            task.project.name,
            task.slug
        ));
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
    // the agent's own settings and the carry list come after, so they win
    env.extend(secrets.iter().cloned());
    for (k, v) in &agent.env {
        env.push((k.clone(), v.clone()));
    }
    // the container's clock zone is the host's, unless the agent's env says otherwise
    if !agent.env.contains_key("TZ") {
        if let Some(tz) = agent::host_tz() {
            env.push(("TZ".to_string(), tz));
        }
    }
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned());
    if let Some(home) = home.as_deref() {
        // the runtime made it for the mounts, as root; the session keeps more there than they hold
        if let Err(err) = crate::carry::claim_home(runtime, &id, home) {
            ui::note(format!(
                "{home} in the container cannot be written to ({err:#}); what the session \
                 keeps in its home will fail there"
            ));
        }
    }
    // the user's own list: tools, files and variables, after the agent's so its env wins
    let list = super::enter::carry_in(paths, p, &id, home.as_deref());
    env.extend(list.env.iter().cloned());
    if let Some(home) = home {
        // the agent's config is mounted at its host path; make that home inside too
        env.push(("HOME".to_string(), home));
    }
    let host = agent::host_platform();
    let path_prefix = match carried {
        // carried only into a container of the host's own platform
        Carried::Ready => format!("{}:", crate::carry::path_prefix(Some(&host))),
        Carried::Skipped if !crate::carry::entries(paths, &task.project.name).is_empty() => {
            format!("{}:", crate::carry::path_prefix(list.platform.as_ref()))
        }
        Carried::Skipped => String::new(),
    };
    // A command with a `/` is never looked up on PATH, so when the carried copy
    // is in place name it outright; the host path may not exist in here.
    let program = match (carried, agent.command.rsplit_once('/')) {
        (Carried::Ready, Some((_, name))) if !name.is_empty() => {
            format!("{}/{}-{}/{name}", agent::CARRY_MOUNT, host.0, host.1)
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

fn on_host(
    task: &Task,
    agent: &agent::Agent,
    secrets: &[(String, String)],
    rest: &[String],
) -> Result<()> {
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
        .envs(secrets.iter().map(|(k, v)| (k, v)))
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir);
    for (k, v) in &agent.env {
        cmd.env(k, v);
    }
    let err = cmd.exec();
    Err(anyhow!("running {}: {err}", agent.command))
}

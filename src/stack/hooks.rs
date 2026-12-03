//! `.dev/hooks/<name>`: project-controlled scripts with the same argument
//! contract as the original helpers (`<slug>`, then the verb's own options)
//! and the same `==>` narration. They run in the worktree with `DEV_*` in
//! the environment and are only ever reached after the trust check.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use crate::manifest;
use crate::ui;

use super::Prepared;

pub fn path(worktree: &std::path::Path, name: &str) -> Option<PathBuf> {
    let p = worktree
        .join(manifest::DIR)
        .join(manifest::HOOKS)
        .join(name);
    if !p.is_file() {
        return None;
    }
    if !executable(&p) {
        // not a hook as far as the lifecycle goes, but never silently
        ui::note(format!(
            "{} is not executable, so it is not run (chmod +x, then trust again)",
            p.display()
        ));
        return None;
    }
    Some(p)
}

#[cfg(unix)]
fn executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `DEV_PROJECT`, `DEV_SLUG`, `DEV_WORKTREE`, `DEV_HOST`, `DEV_URL`,
/// `DEV_PORT_<NAME>`, `COMPOSE_PROJECT_NAME`.
pub fn task_env(p: &Prepared, ports: &BTreeMap<String, u16>) -> Vec<(String, String)> {
    let mut env = vec![
        ("DEV_PROJECT".to_string(), p.task.project.name.clone()),
        ("DEV_SLUG".to_string(), p.task.slug.clone()),
        (
            "DEV_WORKTREE".to_string(),
            p.task.dir.to_string_lossy().into_owned(),
        ),
        ("DEV_HOST".to_string(), p.host.clone()),
        ("DEV_URL".to_string(), p.url.clone()),
        ("COMPOSE_PROJECT_NAME".to_string(), p.name.clone()),
    ];
    for (name, port) in ports {
        env.push((
            format!("DEV_PORT_{}", name.to_ascii_uppercase().replace('-', "_")),
            port.to_string(),
        ));
    }
    env
}

/// Run a hook if the project has it. `Ok(None)` when it does not.
pub fn run_optional(
    p: &Prepared,
    name: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<Option<ExitStatus>> {
    let Some(hook) = path(&p.task.dir, name) else {
        return Ok(None);
    };
    ui::step(format!("hook {name}"));
    let status = Command::new(&hook)
        .arg(&p.task.slug)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("running {}", hook.display()))?;
    Ok(Some(status))
}

/// Run a hook the driver requires (`up`/`down` under `script`) or an
/// optional one that must succeed when present.
pub fn run_required(
    p: &Prepared,
    name: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<()> {
    match run_optional(p, name, args, env)? {
        None => bail!(
            "{} has no {}/{}/{name} hook, and driver = \"script\" needs one",
            p.task.label(),
            manifest::DIR,
            manifest::HOOKS
        ),
        Some(status) if status.success() => Ok(()),
        Some(status) => bail!("hook {name} exited {}", status.code().unwrap_or(-1)),
    }
}

/// An optional hook that, when present, must succeed.
pub fn run_if_present(p: &Prepared, name: &str, env: &[(String, String)]) -> Result<()> {
    if let Some(status) = run_optional(p, name, &[], env)? {
        if !status.success() {
            bail!("hook {name} exited {}", status.code().unwrap_or(-1));
        }
    }
    Ok(())
}

/// Hand the terminal to a replacing hook (`test`, `logs`, `restart`) with
/// the user's extra arguments, and exit with its status.
pub fn exec_replacing(
    p: &Prepared,
    name: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<Option<i32>> {
    let Some(hook) = path(&p.task.dir, name) else {
        return Ok(None);
    };
    let status = Command::new(&hook)
        .arg(&p.task.slug)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .status()
        .with_context(|| format!("running {}", hook.display()))?;
    Ok(Some(status.code().unwrap_or(1)))
}

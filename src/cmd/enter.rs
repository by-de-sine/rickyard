//! The way into a task's app container, shared by `sh` and `agent`: find
//! the container, wake a stack that `sleep` stopped, refuse the states that
//! have their own cure, and carry the user's list in.

use anyhow::{bail, Result};

use crate::carry;
use crate::config::Paths;
use crate::stack::Prepared;
use crate::ui::{self, BIN};

/// The running app container's id. A stack that `sleep` stopped is brought
/// back first, since nobody asked for it to be down; one the user took down
/// is theirs to bring up.
pub fn running_app(paths: &Paths, p: &Prepared) -> Result<String> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    let task = &p.task;
    let app = &p.manifest.stack.app;
    let mut woke = false;
    loop {
        let id = runtime.container_id(&p.name, app);
        let state = id.as_deref().and_then(|id| runtime.state(id));
        match (id, state.as_deref()) {
            (Some(id), Some("running")) => return Ok(id),
            (Some(_), Some("created")) => bail!(
                "{}'s {app} container is created but not running (a rootless podman wedge); \
                 `{BIN} down {p} {s}` then `{BIN} up {p} {s}` clears it",
                task.label(),
                p = task.project.name,
                s = task.slug
            ),
            (id, state) => {
                if !woke && crate::cmd::sleep::asleep(paths, task) {
                    woke = true;
                    ui::step(format!("{} was asleep; waking it", task.label()));
                    crate::cmd::up::launch_and_wait(paths, task)?;
                    continue;
                }
                match id {
                    None => bail!(
                        "{} has no {app} container; `{BIN} up {} {}` brings the stack up",
                        task.label(),
                        task.project.name,
                        task.slug
                    ),
                    Some(_) => bail!(
                        "{}'s {app} container is {}; `{BIN} up {} {}` brings the stack up",
                        task.label(),
                        state.unwrap_or("gone"),
                        task.project.name,
                        task.slug
                    ),
                }
            }
        }
    }
}

/// `sh -c` text that puts the carry directory first on `PATH`, for a
/// container of `platform`, and runs the rest of the line.
pub fn with_carry_path(platform: Option<&(String, String)>) -> String {
    format!(
        "export PATH=\"{}:$PATH\"; exec \"$@\"",
        carry::path_prefix(platform)
    )
}

/// Carry the user's list into the container; what the session's environment gets.
pub fn carry_in(paths: &Paths, p: &Prepared, id: &str, home: Option<&str>) -> carry::Session {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    carry::enter(paths, &p.task, runtime, id, home)
}

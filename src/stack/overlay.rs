//! The host-side compose override, generated per task from the manifest and
//! the runtime, passed as a second `-f`. Its contents are everything that is
//! "because of this machine": uid mapping, loopback-only port publishing,
//! the `.bare` mount at the same absolute path so a worktree's `.git` file
//! resolves inside, extra mounts. Nothing for the user to write, nothing
//! that drifts.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::agent::{self, Agent, Mount, Named};
use crate::config::Paths;
use crate::runtime::Kind;
use crate::ui;

use super::Prepared;

pub fn write(p: &Prepared, paths: &Paths, ports: &BTreeMap<String, u16>) -> Result<PathBuf> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    let app = &p.manifest.stack.app;
    let mut services: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // what every service that runs the project's code needs
    let mut code_lines: Vec<String> = Vec::new();

    // uid mapping: podman rootless keeps the id; docker on linux runs as the
    // user; Docker Desktop maps uids itself.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    match (runtime.kind, cfg!(target_os = "linux")) {
        (Kind::Podman, _) => {
            code_lines.push("    userns_mode: keep-id".to_string());
            code_lines.push(format!("    user: \"{uid}:{gid}\""));
        }
        (Kind::Docker, true) => code_lines.push(format!("    user: \"{uid}:{gid}\"")),
        (Kind::Docker, false) => {}
    }

    let mut volumes: Vec<String> = Vec::new();
    let bare = p.task.project.bare();
    let bare = bare.canonicalize().unwrap_or(bare);
    let bare = format!("{0}:{0}", bare.display());
    for service in p.manifest.stack.code_services() {
        if service != app {
            let mut lines = code_lines.clone();
            lines.push("    volumes:".to_string());
            lines.push(volume_line(&bare)?);
            services.insert(service.to_string(), lines);
        }
    }
    volumes.push(bare);
    for mount in &p.manifest.stack.mounts {
        let mut parts = mount.splitn(3, ':');
        let host = parts.next().unwrap_or("");
        let container = parts.next().unwrap_or("");
        let mode = parts.next();
        if host.is_empty() || container.is_empty() {
            anyhow::bail!("[stack] mounts entry {mount:?} must be host:container[:ro]");
        }
        let host_path = if host.starts_with('/') {
            PathBuf::from(host)
        } else {
            p.task.dir.join(host)
        };
        // pre-create so a missing host directory never becomes a root-owned one
        if !host_path.exists() {
            std::fs::create_dir_all(&host_path)
                .with_context(|| format!("creating mount source {}", host_path.display()))?;
        }
        let host_path = host_path.canonicalize().unwrap_or(host_path);
        match mode {
            Some(m) => volumes.push(format!("{}:{container}:{m}", host_path.display())),
            None => volumes.push(format!("{}:{container}", host_path.display())),
        }
    }
    // every agent's config and credentials, at their host paths, and the
    // user's carry list: what is mounted rather than copied
    let mut mounts = Mounts::default();
    let agents = agents(p, paths);
    for (name, agent) in &agents {
        let (found, missing) = crate::agent::mounts(agent);
        for path in missing {
            mounts.skipped(&path);
        }
        for m in found {
            mounts.agent(name, m);
        }
    }
    // the task's own folder of each agent's sessions, where the agent looks
    // for this working directory's: one per task instead of one for all of them
    for (name, agent) in &agents {
        if let Some(m) = sessions(p, agent) {
            std::fs::create_dir_all(&m.host)
                .with_context(|| format!("creating {}", m.host.display()))?;
            mounts.agent(name, m);
        }
    }
    for m in crate::carry::mounts(paths, &p.task.project.name)? {
        mounts.carried(m);
    }
    let gitconfig = mounts.gitconfig();
    volumes.extend(mounts.lines());
    // the carry directory every project shares, and this project's own
    for (dir, inside) in [
        (crate::agent::carry_dir(paths), crate::agent::CARRY_MOUNT),
        (
            crate::carry::project_dir(paths, &p.task.project.name),
            crate::carry::PROJECT_CARRY_MOUNT,
        ),
    ] {
        std::fs::create_dir_all(&dir)?;
        volumes.push(format!("{}:{inside}:ro", dir.display()));
    }
    let mut app_lines = code_lines;
    // it is mounted at its host path, and the container's home is another one
    if let Some(path) = gitconfig {
        let quoted = serde_json::to_string(&path.replace('$', "$$"))?;
        app_lines.push("    environment:".to_string());
        app_lines.push(format!("      GIT_CONFIG_GLOBAL: {quoted}"));
    }
    app_lines.push("    volumes:".to_string());
    for v in &volumes {
        app_lines.push(volume_line(v)?);
    }
    services.insert(app.clone(), app_lines);

    let bind = if paths.user.router.loopback {
        "127.0.0.1:"
    } else {
        ""
    };
    let mut published: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, spec) in &p.manifest.ports {
        if let (Some(container), Some(host)) = (spec.container, ports.get(name)) {
            let service = spec.service.clone().unwrap_or_else(|| app.clone());
            published
                .entry(service)
                .or_default()
                .push(format!("      - \"{bind}{host}:{container}\""));
        }
    }
    for (service, lines) in published {
        let entry = services.entry(service).or_default();
        entry.push("    ports:".to_string());
        entry.extend(lines);
    }

    let mut text = String::from("# generated by rickyard for this task; do not edit, it is rewritten on every up\nservices:\n");
    for (service, lines) in &services {
        text.push_str(&format!("  {service}:\n"));
        for l in lines {
            text.push_str(l);
            text.push('\n');
        }
    }
    let path = path(p, paths);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// The agents whose files the stack mounts: every one that resolves, the
/// default first, so that where two disagree it is the one that decides.
fn agents(p: &Prepared, paths: &Paths) -> Vec<(String, Agent)> {
    let project = &p.task.project.name;
    let mut named = agent::for_project(paths, project);
    if let Ok(Some(default)) = agent::default_name(paths, project, &named) {
        named.sort_by_key(|n| n.name != default); // stable: the rest stay by name
    }
    let mut out = Vec::new();
    for Named { name, agent } in named {
        match agent {
            Ok(agent) => out.push((name, agent)),
            Err(e) => ui::note(format!(
                "agent {name} does not resolve, so its files are not mounted: {e:#}"
            )),
        }
    }
    out
}

/// The task's own session folder for this agent, over the one the container's
/// working directory would share with every other task.
fn sessions(p: &Prepared, agent: &Agent) -> Option<Mount> {
    let host = agent::sessions_dir(agent, &p.task.dir)?;
    let inside = agent::sessions_dir(agent, Path::new(&p.manifest.stack.workdir))?;
    (host != inside).then(|| Mount {
        host,
        container: inside.to_string_lossy().into_owned(),
        ro: false,
    })
}

/// What the agents and the carry list mount, at most once per path in the
/// container: a runtime refuses a service that mounts one path twice.
#[derive(Default)]
struct Mounts {
    /// Each with the agent that asked for it first.
    list: Vec<(String, Mount)>,
    skipped: Vec<PathBuf>,
}

impl Mounts {
    fn at(&mut self, container: &str) -> Option<&mut (String, Mount)> {
        self.list
            .iter_mut()
            .find(|(_, m)| Path::new(&m.container) == Path::new(container))
    }

    fn skipped(&mut self, path: &Path) {
        if !self.skipped.iter().any(|p| p == path) {
            ui::note(format!(
                "agent mount {} does not exist on this host; skipped",
                path.display()
            ));
            self.skipped.push(path.to_path_buf());
        }
    }

    /// Writable wins over `:ro`: the agent that writes there does not work
    /// without it, and the other loses a guard, not a feature.
    fn agent(&mut self, name: &str, m: Mount) {
        let Some((first, held)) = self.at(&m.container) else {
            self.list.push((name.to_string(), m));
            return;
        };
        if held.ro != m.ro {
            let (ro, rw) = if held.ro {
                (first.as_str(), name)
            } else {
                (name, first.as_str())
            };
            ui::note(format!(
                "{} is mounted writable: {rw} asks for that, {ro} for read-only",
                m.container
            ));
            held.ro = false;
        }
    }

    fn carried(&mut self, m: Mount) {
        match self.at(&m.container) {
            Some((name, held)) => ui::note(format!(
                "{} is mounted for {name} already; the carry list's is left out",
                held.container
            )),
            None => self.list.push((String::new(), m)),
        }
    }

    /// The gitconfig an agent mounts, the default agent's before another's.
    fn gitconfig(&self) -> Option<String> {
        self.list
            .iter()
            .find(|(name, m)| !name.is_empty() && m.container.ends_with("/.gitconfig"))
            .map(|(_, m)| m.container.clone())
    }

    fn lines(self) -> impl Iterator<Item = String> {
        self.list.into_iter().map(|(_, m)| {
            let ro = if m.ro { ":ro" } else { "" };
            format!("{}:{}{ro}", m.host.display(), m.container)
        })
    }
}

/// What this agent needs mounted that the stack was last brought up without:
/// an agent configured, or a login made, since. Read from the override that
/// `up` wrote, so it asks the runtime nothing.
pub fn missing(p: &Prepared, paths: &Paths, agent: &Agent) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path(p, paths)) else {
        return Vec::new();
    };
    let (mounts, _) = agent::mounts(agent);
    mounts
        .into_iter()
        .chain(sessions(p, agent))
        .filter(|m| {
            // the end of a line `volume_line` wrote; one that is writable
            // does for an agent that asked for `:ro`, not the other way round
            let modes: &[&str] = if m.ro { &["", ":ro"] } else { &[""] };
            !modes.iter().any(|mode| {
                volume_line(&format!(":{}{mode}", m.container))
                    .is_ok_and(|line| text.contains(line.trim_start_matches(['-', ' ', '"'])))
            })
        })
        .map(|m| match m.ro {
            false if text.contains(&format!(":{}:ro", m.container)) => {
                format!("{} writable", m.container)
            }
            _ => m.container,
        })
        .collect()
}

fn path(p: &Prepared, paths: &Paths) -> PathBuf {
    paths
        .task_dir(&p.task.project.name, &p.task.slug)
        .join("override.yml")
}

/// One `volumes:` entry. A JSON string is a YAML one; `$$` is compose's
/// literal dollar.
fn volume_line(volume: &str) -> Result<String> {
    let quoted = serde_json::to_string(&volume.replace('$', "$$"))?;
    Ok(format!("      - {quoted}"))
}

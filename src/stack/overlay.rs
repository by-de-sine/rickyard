//! The host-side compose override, generated per task from the manifest and
//! the runtime, passed as a second `-f`. Its contents are everything that is
//! "because of this machine": uid mapping, loopback-only port publishing,
//! the `.bare` mount at the same absolute path so a worktree's `.git` file
//! resolves inside, extra mounts. Nothing for the user to write, nothing
//! that drifts.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::config::Paths;
use crate::runtime::Kind;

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
    let mut gitconfig = None;
    // the agent's config and credentials, at their host paths, and the carry dir
    let agent = crate::agent::for_project(paths, &p.task.project.name);
    if let Ok(agent) = &agent {
        for m in crate::agent::mounts(agent) {
            let ro = if m.ro { ":ro" } else { "" };
            volumes.push(format!("{}:{}{ro}", m.host.display(), m.container));
            if m.container.ends_with("/.gitconfig") {
                gitconfig = Some(m.container);
            }
        }
    }
    // the task's own folder of agent sessions, where the agent looks for
    // this working directory's: one per task instead of one for all of them
    if let Ok(agent) = &agent {
        if let (Some(host), Some(inside)) = (
            crate::agent::sessions_dir(agent, &p.task.dir),
            crate::agent::sessions_dir(agent, std::path::Path::new(&p.manifest.stack.workdir)),
        ) {
            if host != inside {
                std::fs::create_dir_all(&host)
                    .with_context(|| format!("creating {}", host.display()))?;
                volumes.push(format!("{}:{}", host.display(), inside.display()));
            }
        }
    }
    // the user's carry list: what is mounted rather than copied
    volumes.extend(crate::carry::mounts(paths, &p.task.project.name)?);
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
    let dir = paths.task_dir(&p.task.project.name, &p.task.slug);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("override.yml");
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// One `volumes:` entry. A JSON string is a YAML one; `$$` is compose's
/// literal dollar.
fn volume_line(volume: &str) -> Result<String> {
    let quoted = serde_json::to_string(&volume.replace('$', "$$"))?;
    Ok(format!("      - {quoted}"))
}

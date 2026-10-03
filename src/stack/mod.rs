//! The stack engine. Two drivers divide the lifecycle differently and no
//! step ever has two implementations:
//!
//! - `compose`: the tool owns the lifecycle (worktree, ports, env file,
//!   generated override, `compose up --build`, provisioning, serve, routes,
//!   readiness); hooks augment at named points.
//! - `script`: the hooks `up` and `down` are the lifecycle; the tool still
//!   does what is generic before calling `up` (ports, env file) and writes
//!   the route record itself after `up` exits 0, so a hook never writes
//!   state files.
//!
//! Everything here runs after the trust check, and most of it inside the
//! detached worker, narrating with `==>` into the launch log.

pub mod compose;
pub mod hooks;
pub mod overlay;
pub mod script;

use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::config::Paths;
use crate::layout::Task;
use crate::manifest::{self, Driver, Manifest};
use crate::runtime::{self, Runtime};
use crate::ui::{self, BIN};
use crate::{envfile, ports, router, routes, secrets, trust};

/// Allocated ports and the `DEV_*` env for hooks, from `stage`.
pub type Staged = (BTreeMap<String, u16>, Vec<(String, String)>);

/// Everything a verb needs to act on a task's stack, resolved once.
pub struct Prepared {
    pub task: Task,
    pub manifest: Manifest,
    /// Present for the compose driver.
    pub runtime: Option<Runtime>,
    /// `<project>-<slug>`: the compose project name and the hostname label.
    pub name: String,
    /// The preview hostname and URL.
    pub host: String,
    pub url: String,
}

/// Trust, manifest, runtime. The refusal for an untrusted `.dev/` is raised
/// here, before anything project-controlled could run.
pub fn prepare(paths: &Paths, task: &Task) -> Result<Prepared> {
    match trust::status(&paths.state, &task.project.name, &task.dir)? {
        trust::Status::NoDev => bail!(
            "{} has no {}/ directory, so no stack; add {}/{} to the project",
            task.label(),
            manifest::DIR,
            manifest::DIR,
            manifest::FILE
        ),
        trust::Status::Untrusted { changes, .. } => return Err(trust::refusal(task, &changes)),
        trust::Status::Trusted(_) => {}
    }
    let manifest = manifest::load(&task.dir)?.ok_or_else(|| {
        anyhow!(
            "{} has no {}/{}; this project declares no stack",
            task.label(),
            manifest::DIR,
            manifest::FILE
        )
    })?;
    let runtime = match manifest.stack.driver {
        Driver::Compose => Some(runtime::detect(&paths.user.runtime)?),
        Driver::Script => None,
    };
    let name = format!("{}-{}", task.project.name, task.slug);
    let host = router::host(&paths.zone_owned(), &task.project.name, &task.slug, "");
    let url = router::url(paths, &host);
    Ok(Prepared {
        task: task.clone(),
        manifest,
        runtime,
        name,
        host,
        url,
    })
}

impl Prepared {
    pub fn compose_files(&self) -> Vec<PathBuf> {
        self.manifest
            .stack
            .compose
            .iter()
            .map(|f| self.task.dir.join(f))
            .collect()
    }

    /// The route record this stack publishes: preview first, then `[hosts]`.
    pub fn record(
        &self,
        paths: &Paths,
        allocated: &BTreeMap<String, u16>,
    ) -> Option<routes::Record> {
        let zone = paths.zone_owned();
        let mut entries = Vec::new();
        if let Some(name) = self.manifest.preview_port() {
            if let Some(port) = allocated.get(name) {
                entries.push((self.host.clone(), *port));
            }
        }
        for spec in self.manifest.hosts.values() {
            if let Some(port) = allocated.get(&spec.port) {
                entries.push((
                    router::host(
                        &zone,
                        &self.task.project.name,
                        &self.task.slug,
                        &spec.suffix,
                    ),
                    *port,
                ));
            }
        }
        (!entries.is_empty()).then(|| routes::Record {
            project: self.task.project.name.clone(),
            slug: self.task.slug.clone(),
            entries,
        })
    }

    /// Ports, env file and secrets: the generic part of coming up, shared by
    /// both drivers. Returns the allocated ports and the env for hooks.
    pub fn stage(&self, paths: &Paths) -> Result<Staged> {
        let env_path = self.manifest.env_file(&self.task.dir);
        if let Some(template) = &self.manifest.env.template {
            let src = self.task.dir.join(template);
            if !env_path.exists() && src.is_file() {
                ui::step(format!(
                    "seeding {} from {template}",
                    self.manifest.env.file
                ));
                std::fs::copy(&src, &env_path)?;
            }
        }
        ui::step("allocating ports");
        let mut alloc = ports::allocate(
            &paths.state,
            &self.task.project,
            &self.task.dir,
            &self.manifest,
        )?;
        if !alloc.ports.is_empty() {
            ui::note(format!("slot {}", alloc.slot));
        }
        for (name, port) in &alloc.ports {
            ui::note(format!(
                "{name}: {port}{}",
                if alloc.reused { " (kept)" } else { "" }
            ));
        }
        let mut owned: Vec<(String, String)> = Vec::new();
        for (name, spec) in &self.manifest.ports {
            if let Some(p) = alloc.ports.get(name) {
                owned.push((spec.env.clone(), p.to_string()));
            }
        }
        for (k, v) in &self.manifest.env.set {
            owned.push((k.clone(), self.expand(v, &alloc.ports)));
        }
        if !owned.is_empty() {
            let written = envfile::upsert(&env_path, &owned, false)?;
            if !written.is_empty() {
                ui::step(format!(
                    "wrote {} into {}",
                    written.join(", "),
                    self.manifest.env.file
                ));
            }
        }
        // the claim is in the env file now, where a sibling's scan finds it
        drop(alloc.guard.take());
        let seeds = secrets::resolve(paths, &self.task.project.name)?;
        if !seeds.is_empty() {
            let entries: Vec<(String, String)> = seeds
                .iter()
                .map(|s| (s.name.clone(), s.value.clone()))
                .collect();
            let written = envfile::upsert(&env_path, &entries, true)?;
            for s in &seeds {
                if written.contains(&s.name) {
                    ui::step(format!("seeded {} from {}", s.name, s.source));
                }
            }
        }
        let present = envfile::read(&env_path);
        for need in &self.manifest.needs.env {
            if present.get(need).is_none_or(|v| v.is_empty()) {
                ui::note(format!(
                    "this project wants {need} and you have not provided one \
                     ([projects.{}.secrets] {need} = \"env:…\" or \"file:…\" in your config)",
                    self.task.project.name
                ));
            }
        }
        Ok((alloc.ports.clone(), hooks::task_env(self, &alloc.ports)))
    }

    /// `{host}`, `{url}`, `{project}`, `{slug}`, `{port.<name>}`
    pub fn expand(&self, template: &str, ports: &BTreeMap<String, u16>) -> String {
        let mut s = template
            .replace("{host}", &self.host)
            .replace("{url}", &self.url)
            .replace("{project}", &self.task.project.name)
            .replace("{slug}", &self.task.slug)
            .replace("{name}", &self.name);
        for (name, port) in ports {
            s = s.replace(&format!("{{port.{name}}}"), &port.to_string());
        }
        s
    }

    /// Worker side: the whole `up`.
    pub fn up(&self, paths: &Paths) -> Result<()> {
        // The task's state directory is the mark of a stack that was brought
        // up and not destroyed, whether or not it publishes a preview; `reap`
        // reads it to know there is something to take down.
        std::fs::create_dir_all(paths.task_dir(&self.task.project.name, &self.task.slug))?;
        let (allocated, env) = self.stage(paths)?;
        match self.manifest.stack.driver {
            Driver::Compose => compose::up(self, paths, &allocated, &env)?,
            Driver::Script => script::up(self, &env)?,
        }
        ui::step("publishing routes");
        match self.record(paths, &allocated) {
            Some(record) => {
                routes::write(&paths.stacks_dir(), &record)?;
                for (host, port) in &record.entries {
                    ui::note(format!("{host} -> :{port}"));
                }
                router::publish(paths)?;
            }
            None => ui::note("no preview port declared; nothing to publish"),
        }
        if self.manifest.stack.driver == Driver::Compose {
            compose::after_publish(self, paths, &allocated, &env)?;
        }
        ui::step(format!("{} is up at {}", self.task.label(), self.url));
        Ok(())
    }

    /// Foreground: the whole `down`.
    pub fn down(&self, paths: &Paths, destroy: bool) -> Result<()> {
        if let Some(pid) = crate::launch::in_progress(&self.task.dir) {
            ui::step(format!("stopping the launch in progress (pid {pid})"));
            crate::launch::kill(pid);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let (allocated, env) = self.stage_quiet(paths);
        match self.manifest.stack.driver {
            Driver::Compose => compose::down(self, paths, destroy, &env)?,
            Driver::Script => script::down(self, destroy, &env)?,
        }
        let _ = allocated;
        if destroy {
            if routes::remove(
                &paths.stacks_dir(),
                &self.task.project.name,
                &self.task.slug,
            )? {
                ui::step("route record removed");
                router::publish(paths)?;
            }
            let dir = paths.task_dir(&self.task.project.name, &self.task.slug);
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            ui::note(format!(
                "volumes and the route record are gone; the worktree and shared caches are not (`{BIN} reap` is for worktrees)"
            ));
        } else {
            ui::note("volumes and the port claim are kept; `down --destroy` drops the volumes and the route record");
        }
        Ok(())
    }

    /// The env hooks get on `down`, from whatever the env file already says.
    fn stage_quiet(&self, _paths: &Paths) -> (BTreeMap<String, u16>, Vec<(String, String)>) {
        let present = envfile::read(&self.manifest.env_file(&self.task.dir));
        let ports: BTreeMap<String, u16> = self
            .manifest
            .ports
            .iter()
            .filter_map(|(name, spec)| {
                present
                    .get(&spec.env)
                    .and_then(|v| v.parse().ok())
                    .map(|p| (name.clone(), p))
            })
            .collect();
        let env = hooks::task_env(self, &ports);
        (ports, env)
    }
}

//! The compose driver: the tool owns the lifecycle, in this order:
//! worktree -> ports -> env file -> generated override -> `compose up
//! --build` -> `[[provision]]` steps in `app`, in order -> `[serve]` ->
//! republish routes -> `ready` check -> summary. Hooks augment at
//! `pre-up`, `post-provision`, `post-up`, `pre-down`, `post-down`.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::config::Paths;
use crate::runtime::{Kind, Runtime};
use crate::ui::{self, BIN};
use crate::{http, manifest};

use super::{hooks, overlay, Prepared};

pub fn up(
    p: &Prepared,
    paths: &Paths,
    ports: &BTreeMap<String, u16>,
    env: &[(String, String)],
) -> Result<()> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    ui::step("generating the compose override");
    let override_path = overlay::write(p, paths, ports)?;
    ui::note(override_path.display().to_string());
    for volume in &p.manifest.stack.volumes {
        runtime.volume_create(volume)?;
    }
    std::fs::create_dir_all(p.task.dir.join("log"))?;
    hooks::run_if_present(p, "pre-up", env)?;

    let mut files = p.compose_files();
    files.push(override_path);
    // --build, because compose otherwise builds only when the image is missing.
    ui::step(format!("{} compose up --build", runtime.kind.bin()));
    let nurse = Nurse::start(runtime);
    let status = runtime
        .compose(&p.name, &files)
        .args(["up", "--build", "-d", "--remove-orphans"])
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .stdin(Stdio::null())
        .status()
        .context("running compose up")?;
    drop(nurse);
    if !status.success() {
        bail!("compose up exited {}", status.code().unwrap_or(-1));
    }
    let app = app_container(p, runtime)?;
    // The created-wedge: rootless podman sometimes leaves the container
    // created but never started; one down-and-up clears it.
    if runtime.kind == Kind::Podman && runtime.state(&app).as_deref() == Some("created") {
        ui::step("app container is wedged in `created`; down and up once more");
        let _ = runtime
            .compose(&p.name, &files)
            .arg("down")
            .current_dir(&p.task.dir)
            .status();
        let status = runtime
            .compose(&p.name, &files)
            .args(["up", "-d"])
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .current_dir(&p.task.dir)
            .status()?;
        if !status.success() {
            bail!("compose up (retry) exited {}", status.code().unwrap_or(-1));
        }
    }
    let app = app_container(p, runtime)?;
    match runtime.state(&app).as_deref() {
        Some("running") => {}
        other => bail!(
            "app container {} is {} after compose up; see `{} compose -p {} logs`",
            app,
            other.unwrap_or("gone"),
            runtime.kind.bin(),
            p.name
        ),
    }

    for step in &p.manifest.provision {
        if let Some(when) = &step.when {
            if !stale(p, &when.stale)? {
                ui::step(format!("provision: {} (fresh, skipped)", step.run));
                continue;
            }
        }
        ui::step(format!("provision: {}", step.run));
        let _lock = match &step.lock {
            Some(name) => Some(lock(paths, name)?),
            None => None,
        };
        let status = runtime
            .exec(
                &app,
                false,
                false,
                &p.manifest.stack.workdir,
                env,
                &sh_c(&step.run),
            )
            .stdin(Stdio::null())
            .status()
            .with_context(|| format!("running provision step {}", step.run))?;
        if !status.success() {
            bail!(
                "provision step `{}` exited {}",
                step.run,
                status.code().unwrap_or(-1)
            );
        }
    }
    hooks::run_if_present(p, "post-provision", env)?;

    if let Some(serve) = &p.manifest.serve {
        let log = serve
            .log
            .clone()
            .unwrap_or_else(|| "log/serve.log".to_string());
        ui::step(format!("serve: {} (log {log})", serve.run));
        let script = format!(
            "mkdir -p \"$(dirname '{log}')\" && exec {} >'{log}' 2>&1",
            serve.run
        );
        let status = runtime
            .exec(
                &app,
                false,
                true,
                &p.manifest.stack.workdir,
                env,
                &sh_c(&script),
            )
            .stdin(Stdio::null())
            .status()
            .context("starting serve")?;
        if !status.success() {
            bail!("serve `{}` could not be started", serve.run);
        }
    }
    Ok(())
}

/// Republish routes **after** the port answers, or the preview is a 503:
/// the ready check runs once the record is written, through the proxy.
pub fn after_publish(
    p: &Prepared,
    paths: &Paths,
    ports: &BTreeMap<String, u16>,
    env: &[(String, String)],
) -> Result<()> {
    if let Some(ready) = &p.manifest.stack.ready {
        let url = p.expand(&ready.url, ports);
        let timeout = manifest::parse_duration(&ready.timeout)?;
        ui::step(format!(
            "waiting for {url} to answer {} (up to {})",
            ready.status, ready.timeout
        ));
        wait_ready(paths, &url, ready.status, timeout)?;
    }
    hooks::run_if_present(p, "post-up", env)?;
    Ok(())
}

fn wait_ready(paths: &Paths, url: &str, want: u16, timeout: Duration) -> Result<()> {
    let (host, port, path) =
        http::split_url(url).ok_or_else(|| anyhow!("ready.url {url:?} must be http://…"))?;
    // Through the proxy when it is ours; straight at the port otherwise.
    let via_router = paths.user.router.driver == "builtin" && port == paths.user.router.port;
    let addr: std::net::SocketAddr = if via_router {
        format!("{}:{}", paths.user.router.listen, paths.user.router.port).parse()?
    } else {
        ([127, 0, 0, 1], port).into()
    };
    let started = Instant::now();
    let mut last = None;
    while started.elapsed() < timeout {
        last = http::get_status(addr, &host, &path, Duration::from_secs(3));
        if last == Some(want) {
            ui::step(format!(
                "{url} answered {want} after {}s",
                started.elapsed().as_secs()
            ));
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    bail!(
        "{url} did not answer {want} within {}s (last: {}); see `{BIN} logs`",
        timeout.as_secs(),
        last.map(|s| s.to_string())
            .unwrap_or_else(|| "no answer".to_string())
    )
}

pub fn down(p: &Prepared, paths: &Paths, destroy: bool, env: &[(String, String)]) -> Result<()> {
    let runtime = p.runtime.as_ref().expect("compose driver has a runtime");
    hooks::run_if_present(p, "pre-down", env)?;
    let mut files = p.compose_files();
    let override_path = paths
        .task_dir(&p.task.project.name, &p.task.slug)
        .join("override.yml");
    if override_path.is_file() {
        files.push(override_path);
    }
    ui::step(format!(
        "{} compose down{}",
        runtime.kind.bin(),
        if destroy { " -v" } else { "" }
    ));
    let mut cmd = runtime.compose(&p.name, &files);
    cmd.arg("down").arg("--remove-orphans");
    if destroy {
        // named volumes of this project; external shared caches are never touched
        cmd.arg("-v");
    }
    let status = cmd
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .stdin(Stdio::null())
        .status()
        .context("running compose down")?;
    if !status.success() {
        bail!("compose down exited {}", status.code().unwrap_or(-1));
    }
    hooks::run_if_present(p, "post-down", env)?;
    Ok(())
}

pub fn app_container(p: &Prepared, runtime: &Runtime) -> Result<String> {
    runtime
        .container_id(&p.name, &p.manifest.stack.app)
        .ok_or_else(|| {
            anyhow!(
                "no container for service {} in compose project {}",
                p.manifest.stack.app,
                p.name
            )
        })
}

pub fn sh_c(script: &str) -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string(), script.to_string()]
}

/// `when.stale = [source, marker]`: run when the marker is missing or older.
fn stale(p: &Prepared, paths: &[String]) -> Result<bool> {
    let [source, marker] = paths else {
        bail!("when.stale needs exactly [source, marker], got {paths:?}");
    };
    let source = p.task.dir.join(source);
    let marker = p.task.dir.join(marker);
    let Ok(m) = std::fs::metadata(&marker) else {
        return Ok(true);
    };
    let Ok(s) = std::fs::metadata(&source) else {
        return Ok(true);
    };
    Ok(s.modified()? > m.modified()?)
}

fn lock(paths: &Paths, name: &str) -> Result<std::fs::File> {
    let dir = paths.state.join("locks");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.lock"));
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    ui::note(format!("waiting for lock {name}"));
    f.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

/// Rootless podman under systemd does not run healthchecks on its own, so
/// `condition: service_healthy` waits forever. While `compose up` runs, poke
/// every `starting` container's healthcheck. Off for docker.
struct Nurse {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Nurse {
    fn start(runtime: &Runtime) -> Nurse {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if runtime.kind != Kind::Podman {
            return Nurse { stop, thread: None };
        }
        let rt = runtime.clone();
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                for id in rt.starting_containers() {
                    rt.healthcheck_run(&id);
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        Nurse {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Nurse {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

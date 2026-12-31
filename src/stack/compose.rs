//! The compose driver: the tool owns the lifecycle, in this order:
//! worktree -> ports -> env file -> generated override -> `compose up
//! --build` (or a pull and `compose up`, `[stack] images`) -> `[[provision]]` steps in `app`, in order -> `[serve]` ->
//! republish routes -> `ready` check -> summary. Hooks augment at
//! `pre-up`, `post-provision`, `post-up`, `pre-down`, `post-down`.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::config::Paths;
use crate::manifest::Images;
use crate::runtime::{ExecIo, Kind, Runtime};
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
    files.extend(p.user_compose_files(paths));
    let up_args: &[&str] = match p.manifest.stack.images {
        // --build, because compose otherwise builds only when the image is missing.
        Images::Build => &["up", "--build", "-d", "--remove-orphans"],
        // Never --build: it would put a local build under the published name,
        // for every other task that runs it.
        Images::Pull => {
            pull(p, runtime, &files, env)?;
            &["up", "-d", "--remove-orphans"]
        }
    };
    let shown = if up_args.contains(&"--build") {
        "up --build"
    } else {
        "up"
    };
    ui::step(format!("{} compose {shown}", runtime.kind.bin()));
    let mut status = up_once(p, runtime, &files, env, up_args)?;
    for _ in 0..WEDGE_RETRIES {
        let stuck = wedged(p, runtime);
        if stuck.is_empty() {
            break;
        }
        ui::step(format!(
            "{} container(s) stuck in `created`; removing them and up once more",
            stuck.len()
        ));
        // Only those: what did start stays up, so fewer start together next time.
        runtime.remove(&stuck);
        // the same command: without --build, a build that failed would be
        // answered with the old image
        status = up_once(p, runtime, &files, env, up_args)?;
    }
    if !status.success() {
        bail!("compose up exited {}", status.code().unwrap_or(-1));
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
                ExecIo::Batch,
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
        // The container may be the one the last `up` started a server in.
        let marker = format!("{SERVE_MARKER}={}", p.name);
        let status = runtime
            .exec(
                &app,
                ExecIo::Batch,
                &p.manifest.stack.workdir,
                env,
                &sh_c(&stop_marked(&marker)),
            )
            .stdin(Stdio::null())
            .status()
            .context("stopping the previous serve")?;
        if !status.success() {
            bail!("the previous `{}` would not stop", serve.run);
        }
        let mut serve_env = env.to_vec();
        serve_env.push((SERVE_MARKER.to_string(), p.name.clone()));
        ui::step(format!("serve: {} (log {log})", serve.run));
        let script = format!(
            "mkdir -p \"$(dirname '{log}')\" && exec >'{log}' 2>&1 || exit\n{}",
            serve.run
        );
        let status = runtime
            .exec(
                &app,
                ExecIo::Detached,
                &p.manifest.stack.workdir,
                &serve_env,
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

fn up_once(
    p: &Prepared,
    runtime: &Runtime,
    files: &[PathBuf],
    env: &[(String, String)],
    args: &[&str],
) -> Result<ExitStatus> {
    let _nurse = Nurse::start(runtime);
    compose(p, runtime, files)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .stdin(Stdio::null())
        .status()
        .context("running compose up")
}

const WEDGE_RETRIES: usize = 3;

/// The containers to remove before another `up`. Rootless podman sometimes
/// fails to start one of several containers that start at the same moment
/// (crun: `ping_group_range: Invalid argument`) and leaves it in `created`,
/// where nothing can start it. A container that ran and failed also leaves the
/// ones that wait for it in `created`, and running it again would only repeat
/// the failure, so then there is nothing to do.
fn wedged(p: &Prepared, runtime: &Runtime) -> Vec<String> {
    if runtime.kind != Kind::Podman {
        return Vec::new();
    }
    let all = runtime.project_containers(&p.name);
    if all
        .iter()
        .any(|c| c.state == "exited" && c.exit_code != "0")
    {
        return Vec::new();
    }
    all.into_iter()
        .filter(|c| c.state == "created")
        .map(|c| c.id)
        .collect()
}

/// `compose`, reading the env file the tool wrote. On its own compose reads
/// only the `.env` beside the first compose file, so an `[env] file` anywhere
/// else would leave the allocated ports out of `${...}`. That default file is
/// still read when it exists; the task's own comes after it, and wins.
fn compose(p: &Prepared, runtime: &Runtime, files: &[PathBuf]) -> Command {
    let default = files
        .first()
        .and_then(|f| f.parent())
        .map(|dir| dir.join(".env"));
    let own = p.manifest.env_file(&p.task.dir);
    let real = |f: &Path| f.canonicalize().ok();
    let mut env_files = Vec::new();
    if own.is_file() && real(&own) != default.as_deref().and_then(real) {
        env_files.extend(default.filter(|f| f.is_file()));
        env_files.push(own);
    }
    runtime.compose(&p.name, files, &env_files)
}

/// The code services' images, as published now. `up` alone pulls only an
/// image that is missing, so one built here while its tag was unpublished
/// would stay for good. Failing is not fatal: the tag may not be published
/// yet, or the network away, and `up` uses the image that is here or builds it.
fn pull(
    p: &Prepared,
    runtime: &Runtime,
    files: &[PathBuf],
    env: &[(String, String)],
) -> Result<()> {
    ui::step(format!("{} compose pull", runtime.kind.bin()));
    let status = compose(p, runtime, files)
        // without the flag, one image that cannot be pulled interrupts the rest
        .args(["pull", "--quiet", "--ignore-pull-failures"])
        .args(p.manifest.stack.code_services())
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&p.task.dir)
        .stdin(Stdio::null())
        .status()
        .context("running compose pull")?;
    if !status.success() {
        ui::note("not pulled; using the image that is here, or building it");
    }
    Ok(())
}

/// Set on `[serve]`'s process, and so inherited by everything it starts.
const SERVE_MARKER: &str = "RICKYARD_SERVE";

/// Stop every process in the container carrying `marker` in its environment:
/// TERM, ten seconds, then KILL. Found through `/proc`, so a pid reused in a
/// recreated container is never signalled.
fn stop_marked(marker: &str) -> String {
    format!(
        r#"marked() {{
  for e in /proc/[0-9]*/environ; do
    if tr '\0' '\n' 2>/dev/null <"$e" | grep -qxF '{marker}'; then
      p=${{e#/proc/}}; echo "${{p%/environ}}"
    fi
  done
}}
pids=$(marked); [ -z "$pids" ] && exit 0
echo "==> stopping the previous serve"
kill $pids 2>/dev/null
for _ in 1 2 3 4 5 6 7 8 9 10; do
  [ -z "$(marked)" ] && exit 0
  sleep 1
done
kill -9 $(marked) 2>/dev/null
sleep 1
[ -z "$(marked)" ]"#
    )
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
        let record = crate::routes::read(&paths.stacks_dir(), &p.task.project.name, &p.task.slug);
        wait_ready(record, &url, ready.status, timeout)?;
    }
    hooks::run_if_present(p, "post-up", env)?;
    Ok(())
}

fn wait_ready(
    record: Option<crate::routes::Record>,
    url: &str,
    want: u16,
    timeout: Duration,
) -> Result<()> {
    let (https, host, port, path) =
        http::split_url(url).ok_or_else(|| anyhow!("ready.url {url:?} must be a URL"))?;
    // A preview hostname is asked of the app behind it, so readiness does not
    // depend on certificates or on the proxy; anything else is a local port.
    let upstream = record
        .iter()
        .flat_map(|r| &r.entries)
        .find(|(h, _)| h.eq_ignore_ascii_case(&host))
        .map(|(_, port)| *port);
    if https && upstream.is_none() {
        bail!("ready.url {url:?}: https is only for this task's preview ({{url}}); use http://…");
    }
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], upstream.unwrap_or(port)).into();
    let started = Instant::now();
    let mut last = None;
    while started.elapsed() < timeout {
        last = http::get_status(addr, &host, &path, https, Duration::from_secs(3));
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
    files.extend(p.user_compose_files(paths));
    ui::step(format!(
        "{} compose down{}",
        runtime.kind.bin(),
        if destroy { " -v" } else { "" }
    ));
    let mut cmd = compose(p, runtime, &files);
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

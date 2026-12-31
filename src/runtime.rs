//! The container runtime: podman or docker, chosen by probing sockets in
//! order (`$DOCKER_HOST`, the rootless podman socket, Docker Desktop's
//! socket, `/var/run/docker.sock`) unless config says which. Both are
//! driven through their CLI, which share every verb used here; what differs
//! (compose invocation, uid mapping) is behind `Kind`.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Docker,
    Podman,
}

impl Kind {
    pub fn bin(self) -> &'static str {
        match self {
            Kind::Docker => "docker",
            Kind::Podman => "podman",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Runtime {
    pub kind: Kind,
    /// `DOCKER_HOST` to set on every invocation, when a socket was chosen.
    pub host: Option<String>,
}

/// `runtime = "auto" | "docker" | "podman"`.
pub fn detect(choice: &str) -> Result<Runtime> {
    match choice {
        "" | "auto" => auto(),
        "docker" => forced(Kind::Docker),
        "podman" => forced(Kind::Podman),
        other => bail!("runtime = {other:?}; one of auto, docker, podman"),
    }
}

fn forced(kind: Kind) -> Result<Runtime> {
    if !on_path(kind.bin()) {
        bail!(
            "runtime = {:?} but `{}` is not on PATH",
            kind.bin(),
            kind.bin()
        );
    }
    let host = std::env::var("DOCKER_HOST").ok().or_else(|| {
        (kind == Kind::Podman)
            .then(podman_socket)
            .flatten()
            .map(|p| format!("unix://{}", p.display()))
    });
    Ok(Runtime { kind, host })
}

fn auto() -> Result<Runtime> {
    if let Ok(host) = std::env::var("DOCKER_HOST") {
        let kind = if host.contains("podman") && on_path("podman") {
            Kind::Podman
        } else if on_path("docker") {
            Kind::Docker
        } else if on_path("podman") {
            Kind::Podman
        } else {
            bail!("DOCKER_HOST is set but neither docker nor podman is on PATH");
        };
        return Ok(Runtime {
            kind,
            host: Some(host),
        });
    }
    if let Some(sock) = podman_socket() {
        if on_path("podman") {
            return Ok(Runtime {
                kind: Kind::Podman,
                host: Some(format!("unix://{}", sock.display())),
            });
        }
    }
    if let Some(home) = dirs::home_dir() {
        let desktop = home.join(".docker").join("run").join("docker.sock");
        if desktop.exists() && on_path("docker") {
            return Ok(Runtime {
                kind: Kind::Docker,
                host: Some(format!("unix://{}", desktop.display())),
            });
        }
    }
    if Path::new("/var/run/docker.sock").exists() && on_path("docker") {
        return Ok(Runtime {
            kind: Kind::Docker,
            host: None,
        });
    }
    bail!(
        "no container runtime found: set DOCKER_HOST, start rootless podman \
         ($XDG_RUNTIME_DIR/podman/podman.sock), Docker Desktop, or the docker daemon; \
         or set runtime = \"docker\" | \"podman\" in config"
    )
}

fn podman_socket() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let sock = PathBuf::from(dir).join("podman").join("podman.sock");
    sock.exists().then_some(sock)
}

pub fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// A variable the docker or podman client reads for itself: where it finds
/// its own config, storage, socket or libraries. Set in the client's
/// environment for the container's sake, it would move those, or change
/// how it talks to its daemon (`DOCKER_API_VERSION`). Every `DOCKER_`,
/// `CONTAINER_`, `CONTAINERS_` and `PODMAN_` name counts, not a list of the
/// ones known today.
fn client_reads(name: &str) -> bool {
    matches!(name, "HOME" | "PATH" | "TMPDIR")
        || [
            "XDG_",
            "DOCKER_",
            "CONTAINER_",
            "CONTAINERS_",
            "PODMAN_",
            "LD_",
            "DYLD_",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

/// One row of `Runtime::project_containers`.
#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub state: String,
    pub exit_code: String,
}

/// How an `exec` is wired to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecIo {
    /// A person at a terminal: `-it`.
    Terminal,
    /// The caller's stdin is a pipe or a file and the command may read it:
    /// `-i`, no tty, so `sh <task> -- psql < dump.sql` works both ways.
    Piped,
    /// Runs to completion with no stdin (provisioning).
    Batch,
    /// Started and left running: `-d`.
    Detached,
}

impl ExecIo {
    /// For a verb that hands the user's terminal, or their pipe, to the container.
    pub fn for_user() -> ExecIo {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            ExecIo::Terminal
        } else {
            ExecIo::Piped
        }
    }
}

impl Runtime {
    /// The bare CLI with `DOCKER_HOST` applied.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(self.kind.bin());
        if let Some(host) = &self.host {
            c.env("DOCKER_HOST", host);
        }
        c.stdin(Stdio::null());
        c
    }

    /// `<bin> compose -p <project> [--env-file e …] -f a -f b …`; with no env
    /// file named, compose reads the `.env` beside the first `-f`.
    pub fn compose(&self, project: &str, files: &[PathBuf], env_files: &[PathBuf]) -> Command {
        let mut c = self.cmd();
        c.arg("compose").arg("-p").arg(project);
        for f in env_files {
            c.arg("--env-file").arg(f);
        }
        for f in files {
            c.arg("-f").arg(f);
        }
        c.env("COMPOSE_PROJECT_NAME", project);
        c
    }

    fn capture(&self, args: &[&str]) -> Result<String> {
        let out = self
            .cmd()
            .args(args)
            .output()
            .with_context(|| format!("running {} {}", self.kind.bin(), args.join(" ")))?;
        if !out.status.success() {
            return Err(anyhow!(
                "{} {} failed: {}",
                self.kind.bin(),
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The container id for a compose service, in any state.
    pub fn container_id(&self, project: &str, service: &str) -> Option<String> {
        let out = self
            .capture(&[
                "ps",
                "-a",
                "-q",
                "--filter",
                &format!("label=com.docker.compose.project={project}"),
                "--filter",
                &format!("label=com.docker.compose.service={service}"),
            ])
            .ok()?;
        out.lines()
            .next()
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    }

    /// `running`, `created`, `exited`, … from inspect.
    pub fn state(&self, id: &str) -> Option<String> {
        self.capture(&["inspect", "-f", "{{.State.Status}}", id])
            .ok()
    }

    /// Every container of a compose project, in any state (podman's `ps`
    /// fields; docker's has no exit code).
    pub fn project_containers(&self, project: &str) -> Vec<Container> {
        let filter = format!("label=com.docker.compose.project={project}");
        let format = "{{.ID}} {{.State}} {{.ExitCode}}";
        self.capture(&["ps", "-a", "--filter", &filter, "--format", format])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut fields = l.split(' ').map(str::to_string);
                Some(Container {
                    id: fields.next()?,
                    state: fields.next()?,
                    exit_code: fields.next()?,
                })
            })
            .collect()
    }

    pub fn remove(&self, ids: &[String]) {
        let _ = self.cmd().args(["rm", "-f"]).args(ids).output();
    }

    /// The image's `Os` and `Architecture` for a container (the agent carry-in checks it).
    pub fn platform(&self, id: &str) -> Option<(String, String)> {
        let image = self.capture(&["inspect", "-f", "{{.Image}}", id]).ok()?;
        let out = self
            .capture(&[
                "image",
                "inspect",
                "-f",
                "{{.Os}} {{.Architecture}}",
                &image,
            ])
            .ok()?;
        let (os, arch) = out.split_once(' ')?;
        Some((os.to_string(), arch.to_string()))
    }

    /// `exec [-it | -i | -d] -w <workdir> [-e NAME…] <id> <argv…>`. A
    /// variable goes as a bare `-e NAME`, which both runtimes fill in from
    /// their own client's environment, and its value is set there: never on
    /// the command line, where the host's process list would show it. The
    /// few names the runtime client itself reads (see `client_reads`) would
    /// change how the client runs, so they go as `-e NAME=value`; none is a
    /// place for a secret.
    pub fn exec(
        &self,
        id: &str,
        io: ExecIo,
        workdir: &str,
        env: &[(String, String)],
        argv: &[String],
    ) -> Command {
        let mut c = Command::new(self.kind.bin());
        if let Some(host) = &self.host {
            c.env("DOCKER_HOST", host);
        }
        c.arg("exec");
        match io {
            ExecIo::Terminal => {
                c.arg("-it");
            }
            ExecIo::Piped => {
                c.arg("-i");
            }
            ExecIo::Detached => {
                c.arg("-d");
            }
            ExecIo::Batch => {}
        }
        c.arg("-w").arg(workdir);
        for (k, v) in env {
            if client_reads(k) {
                c.arg("-e").arg(format!("{k}={v}"));
            } else {
                c.arg("-e").arg(k);
                c.env(k, v);
            }
        }
        c.arg(id).args(argv);
        c
    }

    /// `exec -i -u 0 <id>`: as root, stdin open, for writing a carried file
    /// where the session's user cannot (a home the runtime made for a mount).
    pub fn exec_root(&self, id: &str) -> Command {
        let mut c = Command::new(self.kind.bin());
        if let Some(host) = &self.host {
            c.env("DOCKER_HOST", host);
        }
        c.args(["exec", "-i", "-u", "0", id]);
        c
    }

    /// Make sure a named volume exists. docker's `volume create` is
    /// idempotent; podman's fails on an existing name, so ask first.
    pub fn volume_create(&self, name: &str) -> Result<()> {
        if self.capture(&["volume", "inspect", name]).is_ok() {
            return Ok(());
        }
        self.capture(&["volume", "create", name]).map(|_| ())
    }

    /// Container ids whose healthcheck is still `starting` (podman nurse).
    pub fn starting_containers(&self) -> Vec<String> {
        self.capture(&["ps", "-q", "--filter", "health=starting"])
            .map(|s| {
                s.lines()
                    .map(str::to_string)
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn healthcheck_run(&self, id: &str) {
        let _ = self.cmd().args(["healthcheck", "run", id]).output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_never_on_the_exec_command_line() {
        let rt = Runtime {
            kind: Kind::Podman,
            host: None,
        };
        let env = vec![
            ("TOKEN".to_string(), "s3cret".to_string()),
            ("HOME".to_string(), "/home/me".to_string()),
            ("DOCKER_API_VERSION".to_string(), "1.99".to_string()),
        ];
        let c = rt.exec("id", ExecIo::Batch, "/app", &env, &["true".to_string()]);
        let args: Vec<String> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "exec",
                "-w",
                "/app",
                "-e",
                "TOKEN",
                "-e",
                "HOME=/home/me",
                "-e",
                "DOCKER_API_VERSION=1.99",
                "id",
                "true"
            ]
        );
        let set: Vec<(String, String)> = c
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert!(set.contains(&("TOKEN".to_string(), "s3cret".to_string())));
        // what the client reads for itself is left alone
        assert!(!set
            .iter()
            .any(|(k, _)| k == "HOME" || k == "DOCKER_API_VERSION"));
    }
}

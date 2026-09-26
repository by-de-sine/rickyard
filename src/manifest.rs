//! `.dev/stack.toml`, the project manifest, committed with the project so a
//! team shares one description of how its stack comes up. What the
//! per-project helpers all had in common is declared here; what they did
//! not stays a script in `.dev/hooks/`.
//!
//! Reading the manifest executes nothing. Anything that does execute it
//! checks the trust record first (see `trust.rs`).

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DIR: &str = ".dev";
pub const FILE: &str = "stack.toml";
pub const HOOKS: &str = "hooks";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
    /// The tool owns the lifecycle; hooks augment at named points.
    Compose,
    /// The hooks `up` and `down` are the lifecycle.
    Script,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub stack: Stack,
    /// Host-side ports, allocated per task, one slot for all of them.
    #[serde(default)]
    pub ports: BTreeMap<String, PortSpec>,
    #[serde(default)]
    pub env: EnvSpec,
    /// Extra hostnames -> ports.
    #[serde(default)]
    pub hosts: BTreeMap<String, HostSpec>,
    /// Run in `app` after `up`, in order.
    #[serde(default)]
    pub provision: Vec<Provision>,
    /// A process started after provisioning.
    pub serve: Option<Serve>,
    /// What the project wants from the user's environment; a declaration reads nothing.
    #[serde(default)]
    pub needs: Needs,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stack {
    #[serde(default = "default_driver")]
    pub driver: Driver,
    /// Compose files, relative to the worktree, in `-f` order.
    #[serde(default)]
    pub compose: Vec<String>,
    /// The service to exec into.
    #[serde(default = "default_app")]
    pub app: String,
    /// Where the worktree is mounted in `app`.
    #[serde(default = "default_workdir")]
    pub workdir: String,
    /// A real readiness check, because `exec -d` returns 0 as soon as the process spawns.
    pub ready: Option<Ready>,
    /// External named volumes to make sure exist before `up` (shared caches,
    /// so the first task pays the install). Never removed by `down --destroy`.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// Extra bind mounts for `app`, `host:container[:ro]`, host side relative to the worktree.
    #[serde(default)]
    pub mounts: Vec<String>,
}

fn default_driver() -> Driver {
    Driver::Compose
}
fn default_app() -> String {
    "app".to_string()
}
fn default_workdir() -> String {
    "/app".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortSpec {
    pub from: u16,
    #[serde(default = "default_step")]
    pub step: u16,
    /// The env-file key that carries the allocated port.
    pub env: String,
    /// The port the preview hostname routes to. At most one.
    #[serde(default)]
    pub preview: bool,
    /// When set, the generated override publishes `127.0.0.1:<host>:<container>` on `service`.
    pub container: Option<u16>,
    pub service: Option<String>,
}

fn default_step() -> u16 {
    1
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EnvSpec {
    /// The task's env file, relative to the worktree.
    #[serde(default = "default_env_file")]
    pub file: String,
    /// Copied to `file` when it does not exist yet.
    pub template: Option<String>,
    /// Keys the tool owns; values may use `{host}`, `{url}`, `{project}`, `{slug}`, `{port.<name>}`.
    #[serde(default)]
    pub set: BTreeMap<String, String>,
}

fn default_env_file() -> String {
    ".env".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostSpec {
    /// A `[ports]` name.
    pub port: String,
    /// Appended to the task's hostname label: `<project>-<slug><suffix>`.
    pub suffix: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provision {
    pub run: String,
    pub when: Option<When>,
    /// Serialise under `<state>/locks/<name>` while it runs (a shared cache is written to).
    pub lock: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct When {
    /// `[source, marker]`: run when the marker is missing or older than the source.
    pub stale: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Serve {
    pub run: String,
    /// Relative to the worktree; default `log/serve.log`.
    pub log: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    /// May use `{url}` and `{host}`.
    pub url: String,
    #[serde(default = "default_status")]
    pub status: u16,
    /// `30s`, `5m`, `1h`.
    #[serde(default = "default_timeout")]
    pub timeout: String,
}

fn default_status() -> u16 {
    200
}
fn default_timeout() -> String {
    "5m".to_string()
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Needs {
    #[serde(default)]
    pub env: Vec<String>,
}

/// The project's `.dev/` directory in this worktree, if it has one.
pub fn dev_dir(worktree: &Path) -> Option<PathBuf> {
    let dir = worktree.join(DIR);
    dir.is_dir().then_some(dir)
}

pub fn path(worktree: &Path) -> PathBuf {
    worktree.join(DIR).join(FILE)
}

/// Parse and validate; `None` when the worktree has no manifest.
pub fn load(worktree: &Path) -> Result<Option<Manifest>> {
    let path = path(worktree);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let manifest: Manifest =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    manifest
        .validate()
        .with_context(|| format!("invalid {}", path.display()))?;
    Ok(Some(manifest))
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        match self.stack.driver {
            Driver::Script => {
                if !self.provision.is_empty() || self.serve.is_some() || self.stack.ready.is_some()
                {
                    bail!(
                        "[[provision]], [serve] and ready belong in the hook under driver = \"script\""
                    );
                }
            }
            Driver::Compose => {
                if self.stack.compose.is_empty() {
                    bail!("driver = \"compose\" needs [stack] compose = [\"<file>\", ...]");
                }
            }
        }
        let previews = self.ports.values().filter(|p| p.preview).count();
        if previews > 1 {
            bail!("only one [ports] entry may be preview = true");
        }
        for (name, spec) in &self.ports {
            if spec.step == 0 {
                bail!("[ports] {name}: step must be at least 1");
            }
            if spec.env.is_empty() {
                bail!("[ports] {name}: env is required");
            }
        }
        for (name, host) in &self.hosts {
            if !self.ports.contains_key(&host.port) {
                bail!(
                    "[hosts] {name} names port {:?}, which [ports] does not define",
                    host.port
                );
            }
        }
        if let Some(ready) = &self.stack.ready {
            parse_duration(&ready.timeout)
                .with_context(|| format!("ready.timeout {:?}", ready.timeout))?;
        }
        Ok(())
    }

    /// The port the preview hostname routes to, if any.
    pub fn preview_port(&self) -> Option<&str> {
        self.ports
            .iter()
            .find(|(_, p)| p.preview)
            .map(|(n, _)| n.as_str())
    }

    pub fn env_file(&self, worktree: &Path) -> PathBuf {
        worktree.join(&self.env.file)
    }
}

/// `30s`, `5m`, `1h`, or bare seconds.
pub fn parse_duration(s: &str) -> Result<std::time::Duration> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s, "s"),
    };
    let n: u64 = num
        .parse()
        .with_context(|| format!("not a duration: {s:?}"))?;
    let secs = match unit {
        "s" | "sec" | "" => n,
        "m" | "min" => n * 60,
        "h" => n * 3600,
        _ => bail!("not a duration: {s:?} (use 30s, 5m, 1h)"),
    };
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s").unwrap().as_secs(), 30);
        assert_eq!(parse_duration("5m").unwrap().as_secs(), 300);
        assert_eq!(parse_duration("1h").unwrap().as_secs(), 3600);
        assert_eq!(parse_duration("7").unwrap().as_secs(), 7);
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn script_driver_rejects_compose_only_sections() {
        let m: Manifest =
            toml::from_str("[stack]\ndriver = \"script\"\n[serve]\nrun = \"bin/dev\"\n").unwrap();
        assert!(m.validate().is_err());
        let m: Manifest = toml::from_str("[stack]\ndriver = \"script\"\n").unwrap();
        assert!(m.validate().is_ok());
    }

    #[test]
    fn compose_driver_needs_files_and_one_preview() {
        let m: Manifest = toml::from_str("[stack]\ndriver = \"compose\"\n").unwrap();
        assert!(m.validate().is_err());
        let m: Manifest = toml::from_str(
            "[stack]\ncompose = [\"docker-compose.yml\"]\n[ports]\na = { from = 1, env = \"A\", preview = true }\nb = { from = 2, env = \"B\", preview = true }\n",
        )
        .unwrap();
        assert!(m.validate().is_err());
    }
}

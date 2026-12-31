//! Where things live and what the user chose: the project root, the state
//! directory, the runtime, the router, secrets. Each path has an
//! environment override (`DEV_SRC`, `DEV_CONFIG`, `DEV_STATE`, `DEV_STACKS`)
//! because the integration tests build throwaway roots, and because a
//! shared box may want them somewhere unusual.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::ui::BIN;

#[derive(Debug, Clone)]
pub struct Paths {
    /// `<root>/<project>/` holds every project.
    pub root: PathBuf,
    /// Tool-owned state: trust approvals, route records, generated overrides, launch markers.
    pub state: PathBuf,
    /// The directory the config file lives in (`file:` secrets are relative to it).
    pub config_dir: PathBuf,
    /// The config file itself, whether or not there is one.
    pub config_file: PathBuf,
    pub user: UserConfig,
}

/// `<config>/config.toml`. Unknown keys are ignored so a newer config keeps
/// working with an older binary.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct UserConfig {
    pub root: Option<String>,
    /// `auto` (default), `docker` or `podman`.
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub router: RouterConfig,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectConfig>,
    /// `[agent]`: the default agent, and one agent's settings.
    #[serde(default)]
    pub agent: crate::agent::AgentConfig,
    /// `[agents.<name>]`: one more agent, started by its name.
    #[serde(default)]
    pub agents: BTreeMap<String, crate::agent::AgentConfig>,
    /// `forge = "auto" | "github" | "none"`, or a `[forge]` table that also
    /// says how `gh` is called.
    #[serde(default)]
    pub forge: ForgeConfig,
    #[serde(default)]
    pub task: TaskConfig,
    #[serde(default)]
    pub ls: LsConfig,
    #[serde(default)]
    pub reap: ReapConfig,
    #[serde(default)]
    pub doctor: DoctorConfig,
    #[serde(default)]
    pub sleep: SleepConfig,
    #[serde(default)]
    pub share: ShareConfig,
    /// `[carry.<name>]`: what of yours goes into every task's container.
    #[serde(default)]
    pub carry: BTreeMap<String, crate::carry::Entry>,
    /// `[secrets]`: secret name -> source, for every project's tasks. A
    /// project's own table replaces a name it shares with this one.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

/// Which of the two layers a setting came from. The shared layer is the
/// top-level tables, for every project's tasks; the project layer is
/// `[projects.<name>]`, for one project's tasks, on top of the shared one
/// and winning where a name is in both. Nothing in one project's layer
/// reaches another project's task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    Shared,
    Project,
}

impl Layer {
    pub fn word(self) -> &'static str {
        match self {
            Layer::Shared => "shared",
            Layer::Project => "project",
        }
    }
}

/// The forge, as a bare word or as a table:
///
/// ```toml
/// forge = "github"
/// # or
/// [forge]
/// provider = "github"
/// gh = "with-my-token gh"
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ForgeConfig {
    Name(String),
    Table {
        /// `auto` (default), `github` or `none`.
        #[serde(default)]
        provider: String,
        /// The command every `gh` call goes through (default `gh`): a prefix
        /// that picks a token, say. Split as a shell would.
        gh: Option<String>,
    },
}

impl Default for ForgeConfig {
    fn default() -> Self {
        ForgeConfig::Name(String::new())
    }
}

impl ForgeConfig {
    pub fn provider(&self) -> &str {
        match self {
            ForgeConfig::Name(n) => n,
            ForgeConfig::Table { provider, .. } => provider,
        }
    }

    pub fn gh(&self) -> Option<&str> {
        match self {
            ForgeConfig::Name(_) => None,
            ForgeConfig::Table { gh, .. } => gh.as_deref(),
        }
    }
}

/// `[router]`: rickyard's own Caddy.
#[derive(Debug, Clone, Deserialize)]
pub struct RouterConfig {
    /// Preview hostnames are `<project>-<slug>.<zone>`.
    #[serde(default = "default_zone")]
    pub zone: String,
    /// The address Caddy serves on.
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    #[serde(default = "default_https_port")]
    pub https_port: u16,
    /// `<ip>:<port>`: serve plain HTTP there, for a proxy in front that
    /// terminates TLS. Replaces `listen` and the two ports.
    pub behind_proxy: Option<String>,
    /// Publish app ports on 127.0.0.1 only (Caddy is the way in).
    #[serde(default = "default_true")]
    pub loopback: bool,
    /// The Caddyfile to regenerate (default `<state>/Caddyfile`).
    pub caddyfile: Option<String>,
    /// This Caddy's admin address. Not Caddy's own default, 2019, so that a
    /// Caddy already running is never reconfigured by accident.
    #[serde(default = "default_admin")]
    pub admin: String,
}

impl Default for RouterConfig {
    fn default() -> Self {
        RouterConfig {
            zone: default_zone(),
            listen: default_listen(),
            http_port: default_http_port(),
            https_port: default_https_port(),
            behind_proxy: None,
            loopback: true,
            caddyfile: None,
            admin: default_admin(),
        }
    }
}

fn default_zone() -> String {
    "localhost".to_string()
}
fn default_listen() -> String {
    "127.0.0.1".to_string()
}
fn default_http_port() -> u16 {
    80
}
fn default_https_port() -> u16 {
    443
}
fn default_true() -> bool {
    true
}
fn default_admin() -> String {
    "localhost:2020".to_string()
}

/// `[task]`: how far `task` goes once the worktree is there. Both default to
/// off, and `--up`, `--no-up`, `--shell` and `--no-shell` answer for one call.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct TaskConfig {
    /// Bring the stack up and watch it, when the project has one.
    #[serde(default)]
    pub up: bool,
    /// End in a host shell in the worktree, when there is a terminal.
    #[serde(default)]
    pub shell: bool,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct LsConfig {
    /// A command whose first stdout line becomes a NOTE column, per task.
    pub annotate: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ReapConfig {
    /// A command run before a row is reaped; non-zero keeps the row.
    pub veto: Option<String>,
    /// Days on the shelf before `reap --expired` may delete (default 60).
    pub shelf_days: Option<u64>,
    /// Days before a task with no commits counts as finished (default 0: at once).
    pub empty_after: Option<u64>,
    /// Days a destroyed task's agent sessions are kept in the state
    /// directory (default 30; 0 keeps none).
    pub history_days: Option<u64>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct DoctorConfig {
    /// Commands run after the sweep: a non-zero exit is a finding, and the
    /// first line it prints is the message.
    #[serde(default)]
    pub checks: Vec<String>,
    /// Days untouched before work with no pull request counts as stale (default 14).
    pub quiet_days: Option<u64>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct SleepConfig {
    /// Hours unused before `sleep` stops a stack (default 8).
    pub idle_hours: Option<f64>,
    /// A command asked per stack; exit 0 means someone is using it, and it
    /// is never stopped, however idle it looks.
    pub busy: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ShareConfig {
    /// Where `share` writes its bundles (default `~/share`).
    pub dir: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ProjectConfig {
    /// Secret name -> source (`env:NAME` or `file:<name-or-path>`), on top
    /// of the shared `[secrets]`. Only names listed in config or stored with
    /// `secret set` are ever read; the environment is never scanned.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Compose files of yours, merged after the project's own and the
    /// generated override: what is true of this machine (resource ceilings,
    /// credential mounts) and not of the project. `~` and paths relative to
    /// the config directory work. They are your files, so no trust approval.
    #[serde(default)]
    pub compose: Vec<String>,
    /// `[projects.<name>.agent]`: the same keys as `[agent]`, on top of it
    /// for this project's tasks (see `agent::resolve`).
    #[serde(default)]
    pub agent: crate::agent::AgentConfig,
    /// `[projects.<name>.agents.<agent>]`: the same keys as `[agents.<agent>]`,
    /// on top of it, or an agent only this project's tasks have.
    #[serde(default)]
    pub agents: BTreeMap<String, crate::agent::AgentConfig>,
    /// `[projects.<name>.carry.<entry>]`: the same shape as `[carry.<entry>]`,
    /// for this project's tasks only, replacing a shared entry of the same name.
    #[serde(default)]
    pub carry: BTreeMap<String, crate::carry::Entry>,
}

pub fn load() -> Result<Paths> {
    let config_file = match std::env::var_os("DEV_CONFIG") {
        Some(p) => PathBuf::from(p),
        None => dirs::config_dir()
            .unwrap_or_else(|| home().join(".config"))
            .join(BIN)
            .join("config.toml"),
    };
    let user = if config_file.is_file() {
        let text = std::fs::read_to_string(&config_file)
            .with_context(|| format!("reading {}", config_file.display()))?;
        toml::from_str::<UserConfig>(&text)
            .with_context(|| format!("parsing {}", config_file.display()))?
    } else {
        UserConfig::default()
    };
    let root = match std::env::var_os("DEV_SRC") {
        Some(p) => PathBuf::from(p),
        None => match &user.root {
            Some(r) => expand_tilde(r),
            None => home().join("src"),
        },
    };
    let state = match std::env::var_os("DEV_STATE") {
        Some(p) => PathBuf::from(p),
        None => match dirs::state_dir() {
            // Linux: ~/.local/state/rickyard
            Some(d) => d.join(BIN),
            // macOS has no state dir; keep state beside the config, one level down.
            None => dirs::data_local_dir()
                .unwrap_or_else(|| home().join(".local").join("share"))
                .join(BIN)
                .join("state"),
        },
    };
    // `git -C` and hooks run elsewhere, so a relative override is pinned here
    let root = std::path::absolute(&root).context("resolving the project root")?;
    let state = std::path::absolute(&state).context("resolving the state directory")?;
    // and a relative DEV_CONFIG would leave every path made from its
    // directory relative, where a container mount target must be absolute
    let config_dir = match config_file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let config_dir = std::path::absolute(&config_dir).context("resolving the config directory")?;
    Ok(Paths {
        root,
        state,
        config_dir,
        config_file,
        user,
    })
}

impl Paths {
    /// Route records live here; `DEV_STACKS` overrides.
    pub fn stacks_dir(&self) -> PathBuf {
        match std::env::var_os("DEV_STACKS") {
            Some(p) => {
                let p = PathBuf::from(p);
                std::path::absolute(&p).unwrap_or(p)
            }
            None => self.state.join("stacks"),
        }
    }

    /// Per-task state: generated override, launch marker.
    pub fn task_dir(&self, project: &str, slug: &str) -> PathBuf {
        self.state.join("tasks").join(format!("{project}--{slug}"))
    }

    pub fn zone_owned(&self) -> String {
        std::env::var("DEV_ZONE").unwrap_or_else(|_| self.user.router.zone.clone())
    }

    pub fn project_config(&self, project: &str) -> ProjectConfig {
        self.user.projects.get(project).cloned().unwrap_or_default()
    }
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_tilde(s: &str) -> PathBuf {
    match s.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if s == "~" => home(),
        None => PathBuf::from(s),
    }
}

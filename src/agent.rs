//! The coding agents: whatever commands the user configured, run where the
//! toolchain is. An `[agents.<name>]` table in user config carries `preset`,
//! `command`, `args`, `mounts`, `env`, `carry`, `install` and `sessions`, and
//! `rickyard <name>` starts it; presets for Claude Code and Codex make the
//! common case one line. `[projects.<project>.agents.<name>]` takes the same
//! keys for one project's tasks, on top: see `resolve` for how the two
//! combine.
//!
//! An `[agent]` block with a `preset` or a `command` is an agent too, named
//! after either, and `[projects.<project>.agent]` sits on it the same way.
//! `[agent] default` says which one `rickyard agent` starts.
//!
//! `for_project` is the one way any verb learns a task's agents, so the one
//! that runs, the files and session folders the override mounts, what `reap`
//! keeps and the clock `sleep` reads all agree.
//!
//! Carry-in: for agents distributed as a single native binary, the host's
//! copy is carried into the container on entry, version-stamped, installed
//! by rename onto the name, and put first on `PATH`, so the image's pinned
//! copy is never what runs ("the container's copy is too old for the API"
//! is a failure mode every agent vendor now has). It happens only when host
//! and container are the same OS and architecture; on a mismatch, every
//! macOS host included, the image's own copy runs and the preset's
//! in-container `install` command is what to point at.

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{expand_tilde, Paths};
use crate::runtime::Runtime;
use crate::ui::{self, BIN};

/// Where carried binaries live on the host, and where they are mounted.
pub const CARRY_MOUNT: &str = "/opt/rickyard/carry";

/// One agent's settings: `[agents.<name>]`, or those in `[agent]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct AgentConfig {
    /// `[agent]` only: the name of the agent `rickyard agent` starts. Beside
    /// the settings, not around them: a flattened struct would cost a config
    /// error its line number.
    pub default: Option<String>,
    /// `claude` or `codex`: fills in whatever is not set below.
    pub preset: Option<String>,
    /// A program and its arguments: a list, or a string split as a shell
    /// would (the two forms compose's `command` takes).
    pub command: Option<CommandLine>,
    /// Arguments after the command's own and before what the user typed.
    #[serde(default)]
    pub args: Vec<String>,
    /// Host paths mounted at the same path in the container; `:ro` allowed.
    pub mounts: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub carry: Option<bool>,
    /// How to install the agent inside the container when it cannot be carried.
    pub install: Option<String>,
    /// Where the agent keeps one working directory's sessions; `{cwd}` is
    /// that directory with everything but letters and digits as `-`. Lets a
    /// task have its own folder, and `reap` keep it for a while.
    pub sessions: Option<String>,
}

impl AgentConfig {
    /// No setting of an agent's own; `default` is not one.
    fn is_empty(&self) -> bool {
        *self
            == AgentConfig {
                default: self.default.clone(),
                ..Default::default()
            }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum CommandLine {
    Line(String),
    Words(Vec<String>),
}

impl CommandLine {
    /// `(program, arguments)`; `table` names where it was written.
    fn split(&self, table: &str) -> Result<(String, Vec<String>)> {
        let mut words = match self {
            CommandLine::Line(line) => {
                shell_words::split(line).with_context(|| format!("{table} command = {line:?}"))?
            }
            CommandLine::Words(words) => words.clone(),
        };
        if words.first().is_none_or(|w| w.is_empty()) {
            bail!("{table} command names no program");
        }
        let program = words.remove(0);
        Ok((program, words))
    }
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub command: String,
    /// Before whatever the user typed.
    pub args: Vec<String>,
    pub mounts: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub carry: bool,
    pub install: Option<String>,
    pub sessions: Option<String>,
}

/// Claude keeps its state in `~/.claude` and its account in `~/.claude.json`,
/// or in `<config dir>/.claude.json` when `CLAUDE_CONFIG_DIR` says so. A file
/// bind mount pins an inode, and claude rewrites that file by rename, so a
/// mounted `~/.claude.json` goes stale inside the container. When the account
/// file already lives in `~/.claude`, mount only the directory and point
/// `CLAUDE_CONFIG_DIR` at it.
fn claude_preset() -> Agent {
    claude_preset_for(&expand_tilde("~/.claude"))
}

fn claude_preset_for(dir: &Path) -> Agent {
    let mut env: BTreeMap<String, String> =
        [("DISABLE_AUTOUPDATER".to_string(), "1".to_string())].into();
    let mut mounts = vec!["~/.claude".to_string()];
    if dir.join(".claude.json").exists() {
        env.insert(
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.to_string_lossy().into_owned(),
        );
    } else {
        mounts.push("~/.claude.json".to_string());
    }
    mounts.push("~/.gitconfig:ro".to_string());
    Agent {
        command: "claude".to_string(),
        args: Vec::new(),
        mounts,
        env,
        carry: true,
        install: Some("curl -fsSL https://claude.ai/install.sh | bash".to_string()),
        sessions: Some(format!("{}/projects/{{cwd}}", dir.display())),
    }
}

/// The host's time zone as a TZ value: `TZ` itself, else the zone
/// `/etc/localtime` points into.
pub fn host_tz() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        if !tz.is_empty() {
            return Some(tz);
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let text = target.to_string_lossy();
    text.split_once("zoneinfo/").map(|(_, z)| z.to_string())
}

/// The names `preset` takes.
pub const PRESETS: &[&str] = &["claude", "codex"];

/// One agent a project's tasks can start. One that does not resolve is still
/// listed, with why: its name is taken, its files and its sessions exist, and
/// a verb that needs to know where cannot treat it as absent.
pub struct Named {
    pub name: String,
    pub agent: Result<Agent>,
}

/// Every agent configured for a project's tasks, by name: the `[agents.*]`
/// tables, shared and the project's own, and the one an `[agent]` block
/// defines. In each of the two layers one table sets an agent up; two would
/// leave no answer to which wins, so that is an error on that agent.
pub fn for_project(paths: &Paths, project: &str) -> Vec<Named> {
    let user = &paths.user;
    let own = paths.project_config(project);
    let block = block_name(&user.agent, &own.agent);
    let names: BTreeSet<&String> = user
        .agents
        .keys()
        .chain(own.agents.keys())
        .chain(&block)
        .collect();
    let own_prefix = format!("projects.{project}.");
    names
        .into_iter()
        .map(|name| {
            let in_block = block.as_ref() == Some(name);
            let layer = |prefix: &str, block: &AgentConfig, named: Option<&AgentConfig>| {
                let block = Some(block).filter(|b| in_block && !b.is_empty());
                one_table(name, prefix, block, named)
            };
            let agent = layer("", &user.agent, user.agents.get(name)).and_then(|shared| {
                let own = layer(&own_prefix, &own.agent, own.agents.get(name))?;
                resolve((&shared.0, &shared.1), (&own.0, &own.1))
            });
            Named {
                name: name.clone(),
                agent,
            }
        })
        .collect()
}

/// The table that sets an agent up in one layer, and what it is called there:
/// the `[agent]` block when that is where the agent is, else the agent's own.
fn one_table(
    name: &str,
    prefix: &str,
    block: Option<&AgentConfig>,
    named: Option<&AgentConfig>,
) -> Result<(AgentConfig, String)> {
    let table = format!("[{prefix}agents.{name}]");
    match (block, named) {
        (Some(_), Some(_)) => {
            bail!("[{prefix}agent] and {table} both set up {name}; keep one of them")
        }
        (Some(block), None) => Ok((block.clone(), format!("[{prefix}agent]"))),
        (None, named) => Ok((named.cloned().unwrap_or_default(), table)),
    }
}

/// `for_project` where every one has to resolve: for a verb that acts on
/// where the agents keep their files, "could not tell" is not "nowhere".
pub fn all(paths: &Paths, project: &str) -> Result<Vec<Agent>> {
    for_project(paths, project)
        .into_iter()
        .map(|n| n.agent.with_context(|| format!("agent {}", n.name)))
        .collect()
}

/// The name of the agent an `[agent]` block defines, a project's block on top
/// of the shared one: its preset's, else its command's file name.
fn block_name(shared: &AgentConfig, own: &AgentConfig) -> Option<String> {
    if let Some(preset) = own.preset.as_ref().or(shared.preset.as_ref()) {
        return Some(preset.clone());
    }
    let command = own.command.as_ref().or(shared.command.as_ref())?;
    Some(
        command
            .split("[agent]")
            .ok()
            .and_then(|(program, _)| {
                let name = Path::new(&program).file_name()?;
                Some(name.to_string_lossy().into_owned())
            })
            // a line that names no program is an agent that does not
            // resolve, and starting it says why
            .unwrap_or_else(|| "agent".to_string()),
    )
}

/// Every name configured anywhere, and whether the user chose it, as the key
/// of an `[agents.<name>]` table. The others come from an `[agent]` block.
pub fn names(paths: &Paths) -> BTreeMap<String, bool> {
    let user = &paths.user;
    let mut out: BTreeMap<String, bool> = BTreeMap::new();
    let none = AgentConfig::default();
    for own in std::iter::once(&none).chain(user.projects.values().map(|p| &p.agent)) {
        out.extend(block_name(&user.agent, own).map(|n| (n, false)));
    }
    let projects = user.projects.values().flat_map(|p| p.agents.keys());
    out.extend(
        user.agents
            .keys()
            .chain(projects)
            .map(|n| (n.clone(), true)),
    );
    out
}

/// The agent `rickyard agent` starts in a project's tasks: the project's
/// `default`, the shared one, the one an `[agent]` block defines, or the only
/// one there is. `None` when none is configured at all.
pub fn default_name(paths: &Paths, project: &str, agents: &[Named]) -> Result<Option<String>> {
    let shared = &paths.user.agent;
    let own = paths.project_config(project).agent;
    let table = format!("[projects.{project}.agent]");
    for (table, default) in [(table.as_str(), &own.default), ("[agent]", &shared.default)] {
        let Some(name) = default else { continue };
        if !agents.iter().any(|a| &a.name == name) {
            bail!(
                "{table} default = {name:?}, which is not an agent of {project}'s; {}",
                listed(agents)
            );
        }
        return Ok(Some(name.clone()));
    }
    if let Some(name) = block_name(shared, &own) {
        return Ok(Some(name));
    }
    match agents {
        [] => Ok(None),
        [one] => Ok(Some(one.name.clone())),
        _ => bail!(
            "{project} has several agents and no default: {}; start one by name \
             (`{BIN} {}`), or set [agent] default = \"…\" in your config",
            join(agents),
            crate::cli::agent_word(&agents[0].name)
        ),
    }
}

/// The agent to start in a project's task: the one named, else the default.
pub fn pick(paths: &Paths, project: &str, name: Option<&str>) -> Result<(String, Agent)> {
    let mut agents = for_project(paths, project);
    let name = match name {
        Some(name) => name.to_string(),
        None => default_name(paths, project, &agents)?.ok_or_else(|| {
            anyhow!(
                "no agent configured: set [agent] preset = \"claude\" (or \"codex\"), or \
                 command = \"…\", in your config"
            )
        })?,
    };
    match agents.iter().position(|a| a.name == name) {
        Some(i) => Ok((name, agents.swap_remove(i).agent?)),
        None => bail!("{name} is not an agent of {project}'s; {}", listed(&agents)),
    }
}

fn join(agents: &[Named]) -> String {
    let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    names.join(", ")
}

fn listed(agents: &[Named]) -> String {
    match agents {
        [] => "it has none".to_string(),
        some => format!("it has {}", join(some)),
    }
}

/// Settings written in an `[agent]` block that names no agent, where agents
/// are configured by name: they sit on nothing, which is worth saying.
pub fn stray(paths: &Paths, project: &str) -> Option<String> {
    let shared = &paths.user.agent;
    let own = paths.project_config(project);
    let by_name = !paths.user.agents.is_empty() || !own.agents.is_empty();
    let own = own.agent;
    if !by_name || block_name(shared, &own).is_some() {
        return None;
    }
    let (table, named) = if !own.is_empty() {
        (
            format!("[projects.{project}.agent]"),
            format!("[projects.{project}.agents.<name>]"),
        )
    } else if !shared.is_empty() {
        ("[agent]".to_string(), "[agents.<name>]".to_string())
    } else {
        return None;
    };
    Some(format!(
        "{table} has settings but no preset or command, so they reach no agent here; \
         one agent's settings go in {named}"
    ))
}

fn preset(name: Option<&str>, table: &str) -> Result<Option<Agent>> {
    Ok(match name {
        None => None,
        Some("claude") => Some(claude_preset()),
        Some("codex") => Some(Agent {
            command: "codex".to_string(),
            args: Vec::new(),
            mounts: vec!["~/.codex".to_string(), "~/.gitconfig:ro".to_string()],
            env: BTreeMap::new(),
            carry: true,
            install: Some("npm install -g @openai/codex".to_string()),
            // codex files sessions by date, not by directory
            sessions: None,
        }),
        Some(other) => bail!("{table} preset = {other:?}; one of {}", PRESETS.join(", ")),
    })
}

/// One agent's shared table and the project's own on top, each with the name
/// it goes by in the config. A key the project sets replaces the shared one
/// (`preset`, `carry`, `install`, `sessions`), except that `env` is merged
/// with the project's winning and `mounts` and `args` are added to the shared
/// ones. A project's `command` replaces the shared command and the shared
/// `args` with it, so a project can start from nothing. A preset fills in
/// whatever neither layer set.
fn resolve(
    (shared, shared_table): (&AgentConfig, &str),
    (own, own_table): (&AgentConfig, &str),
) -> Result<Agent> {
    let preset = match &own.preset {
        Some(name) => preset(Some(name), own_table)?,
        None => preset(shared.preset.as_deref(), shared_table)?,
    };
    let (command, mut args) = match (&own.command, &shared.command, &preset) {
        (Some(line), _, _) => line.split(own_table)?,
        (None, Some(line), _) => {
            let (command, mut args) = line.split(shared_table)?;
            args.extend(shared.args.iter().cloned());
            (command, args)
        }
        (None, None, Some(preset)) => {
            let mut args = preset.args.clone();
            args.extend(shared.args.iter().cloned());
            (preset.command.clone(), args)
        }
        (None, None, None) => bail!(
            "{} names no program: set preset = \"claude\" (or \"codex\"), or command = \"…\", in it",
            if own.is_empty() { shared_table } else { own_table }
        ),
    };
    args.extend(own.args.iter().cloned());
    let mut env = preset.as_ref().map(|p| p.env.clone()).unwrap_or_default();
    env.extend(shared.env.clone());
    env.extend(own.env.clone());
    let mut mounts = shared
        .mounts
        .clone()
        .or_else(|| preset.as_ref().map(|p| p.mounts.clone()))
        .unwrap_or_default();
    mounts.extend(own.mounts.iter().flatten().cloned());
    Ok(Agent {
        mounts: one_per_path(mounts),
        command,
        args,
        env,
        carry: own
            .carry
            .or(shared.carry)
            .or(preset.as_ref().map(|p| p.carry))
            .unwrap_or(false),
        install: own
            .install
            .clone()
            .or_else(|| shared.install.clone())
            .or_else(|| preset.as_ref().and_then(|p| p.install.clone())),
        sessions: own
            .sessions
            .clone()
            .or_else(|| shared.sessions.clone())
            .or_else(|| preset.as_ref().and_then(|p| p.sessions.clone())),
    })
}

/// At most one mount per path: a runtime refuses a service that mounts one
/// path twice. A later entry replaces an earlier one for the same path, its
/// `:ro` or not included, so a project's mount wins over a shared one, as
/// every project key does.
fn one_per_path(mounts: Vec<String>) -> Vec<String> {
    let path = |m: &str| expand_tilde(m.strip_suffix(":ro").unwrap_or(m));
    let mut out: Vec<String> = Vec::new();
    for m in mounts {
        match out.iter().position(|o| path(o) == path(&m)) {
            Some(i) => out[i] = m,
            None => out.push(m),
        }
    }
    out
}

/// The agent's session folder for work done in `cwd`. A template without
/// `{cwd}` would be one folder for every task, which is not a task's.
pub fn sessions_dir(agent: &Agent, cwd: &Path) -> Option<PathBuf> {
    let template = agent.sessions.as_deref()?;
    if !template.contains("{cwd}") {
        return None;
    }
    let dashed: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Some(expand_tilde(&template.replace("{cwd}", &dashed)))
}

/// A mount as `host:container[:ro]`, host and container the same path.
pub struct Mount {
    pub host: PathBuf,
    pub container: String,
    pub ro: bool,
}

/// The agent's mounts that exist on the host, and the paths of those that do
/// not: bind-mounting a missing file would create a directory in its place.
pub fn mounts(agent: &Agent) -> (Vec<Mount>, Vec<PathBuf>) {
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for spec in &agent.mounts {
        let (path, ro) = match spec.strip_suffix(":ro") {
            Some(p) => (p, true),
            None => (spec.as_str(), false),
        };
        let host = expand_tilde(path);
        if !host.exists() {
            missing.push(host);
            continue;
        }
        // The container path is where the user said the file lives; only the
        // host source is resolved, so a symlinked dotfile stays at its own name.
        // Component by component, so one path has one spelling.
        let container: PathBuf = host.components().collect();
        let container = container.to_string_lossy().into_owned();
        let host = host.canonicalize().unwrap_or(host);
        out.push(Mount {
            container,
            host,
            ro,
        });
    }
    (out, missing)
}

pub fn carry_dir(paths: &Paths) -> PathBuf {
    paths.state.join("carry")
}

/// The host binary for `command`, resolved on `PATH`.
pub fn host_binary(command: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let p = PathBuf::from(command);
        return p.is_file().then_some(p);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(command))
        .find(|p| executable(p))
}

/// A file this user could run; a plain one earlier on `PATH` hides nothing.
fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a NUL-terminated path, read only.
    path.is_file() && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
}

/// A version stamp for a binary: the `versions/<x.y.z>` segment of its real
/// path when it is laid out like a native installer, else its size and mtime.
pub fn stamp(binary: &Path) -> String {
    let real = binary
        .canonicalize()
        .unwrap_or_else(|_| binary.to_path_buf());
    let mut comps = real
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned());
    while let Some(c) = comps.next() {
        if c == "versions" {
            if let Some(v) = comps.next() {
                return v;
            }
        }
    }
    match std::fs::metadata(&real) {
        Ok(m) => {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("size{}-mtime{mtime}", m.len())
        }
        Err(_) => "unknown".to_string(),
    }
}

/// `(os, arch)` of this host in the runtime's vocabulary.
pub fn host_platform() -> (String, String) {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    (os.to_string(), arch.to_string())
}

pub enum Carried {
    /// The carried copy is current; `PATH` should start with the carry mount.
    Ready,
    /// Skipped: the image's own copy runs.
    Skipped,
}

/// Carry the host's binary into the carry directory when it is stale there,
/// if the container is the same OS and architecture.
pub fn carry(paths: &Paths, agent: &Agent, runtime: &Runtime, container: &str) -> Result<Carried> {
    if !agent.carry {
        return Ok(Carried::Skipped);
    }
    let Some(binary) = host_binary(&agent.command) else {
        ui::note(format!(
            "{} is not on this host's PATH, so nothing to carry in; the image's own copy runs",
            agent.command
        ));
        return Ok(Carried::Skipped);
    };
    let (host_os, host_arch) = host_platform();
    match runtime.platform(container) {
        Some((os, arch)) if os == host_os && arch == host_arch => {}
        Some((os, arch)) => {
            ui::note(format!(
                "container is {os}/{arch}, host is {host_os}/{host_arch}: the host's {} cannot be carried in, \
                 so the image's own copy is what runs{}",
                agent.command,
                agent
                    .install
                    .as_ref()
                    .map(|i| format!("; to update it inside, run `{i}`"))
                    .unwrap_or_default()
            ));
            // a copy an older rickyard left at the top of the carry
            // directory is on this container's PATH, and cannot run here
            if let Some(name) = binary.file_name().and_then(|n| n.to_str()) {
                let dir = carry_dir(paths);
                if let Ok(_lock) = crate::carry::lock(&dir) {
                    crate::carry::retire_native(&dir, name);
                }
            }
            return Ok(Carried::Skipped);
        }
        None => {
            ui::note("could not read the container's platform; not carrying the agent in");
            return Ok(Carried::Skipped);
        }
    }
    let dir = carry_dir(paths);
    let _lock = crate::carry::lock(&dir)?;
    let name = binary
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| agent.command.clone());
    let want = stamp(&binary);
    // under this platform's directory: a container of another platform
    // mounts the same carry directory and must not find this copy on PATH
    crate::carry::retire(&dir, &name);
    if crate::carry::install_file(&crate::carry::native_dir(&dir), &name, &binary, &want)? {
        ui::step(format!(
            "carrying the host's {name} ({want}) into the container"
        ));
    }
    Ok(Carried::Ready)
}

/// Also carry this very binary, so `rickyard copy` works from inside.
pub fn carry_self(paths: &Paths) -> Result<()> {
    let exe = std::env::current_exe()?;
    let dir = carry_dir(paths);
    let _lock = crate::carry::lock(&dir)?;
    let want = format!("{}-{}", env!("CARGO_PKG_VERSION"), stamp(&exe));
    crate::carry::retire(&dir, crate::ui::BIN);
    crate::carry::install_file(&crate::carry::native_dir(&dir), crate::ui::BIN, &exe, &want)?;
    Ok(())
}

#[cfg(test)]
mod layer_tests {
    use super::*;

    fn config(text: &str) -> AgentConfig {
        toml::from_str(text).unwrap()
    }

    fn resolve(shared: &AgentConfig, project: &str, own: &AgentConfig) -> Result<Agent> {
        let table = format!("[projects.{project}.agent]");
        super::resolve((shared, "[agent]"), (own, &table))
    }

    #[test]
    fn a_project_adds_to_the_shared_agent_and_wins_where_both_say() {
        let shared = config(
            "command = \"agent --fast\"\nargs = [\"--shared\"]\nmounts = [\"/a\"]\n\
             env = { A = \"shared\", B = \"shared\" }\ninstall = \"get-agent\"\n",
        );
        let own = config(
            "args = [\"--mine\", \"x\"]\nmounts = [\"/b:ro\"]\nenv = { B = \"mine\" }\ncarry = true\n",
        );
        let a = resolve(&shared, "alpha", &own).unwrap();
        assert_eq!(a.command, "agent");
        assert_eq!(a.args, ["--fast", "--shared", "--mine", "x"]);
        assert_eq!(a.mounts, ["/a", "/b:ro"]);
        assert_eq!(a.env["A"], "shared");
        assert_eq!(a.env["B"], "mine");
        assert!(a.carry);
        assert_eq!(a.install.as_deref(), Some("get-agent"));
        // nothing of the project's when there is none
        let a = resolve(&shared, "beta", &AgentConfig::default()).unwrap();
        assert_eq!(a.args, ["--fast", "--shared"]);
        assert_eq!(a.mounts, ["/a"]);
        assert_eq!(a.env["B"], "shared");
    }

    #[test]
    fn a_projects_command_starts_from_nothing_but_its_own_args() {
        let shared = config("command = \"agent --fast\"\nargs = [\"--shared\"]\n");
        let own = config("command = [\"other\", \"--own\"]\nargs = [\"--more\"]\n");
        let a = resolve(&shared, "alpha", &own).unwrap();
        assert_eq!(a.command, "other");
        assert_eq!(a.args, ["--own", "--more"]);
    }

    #[test]
    fn a_presets_mounts_are_the_base_a_project_adds_to() {
        let shared = config("preset = \"codex\"\n");
        let own = config("mounts = [\"~/.alpha\"]\n");
        let a = resolve(&shared, "alpha", &own).unwrap();
        assert_eq!(a.command, "codex");
        assert_eq!(a.mounts, ["~/.codex", "~/.gitconfig:ro", "~/.alpha"]);
        // a project's mount of a path the preset already mounts replaces it
        let own = config("mounts = [\"~/.gitconfig\"]\n");
        let a = resolve(&shared, "alpha", &own).unwrap();
        assert_eq!(a.mounts, ["~/.codex", "~/.gitconfig"]);
        // a project may pick another preset; its table is named when it is wrong
        let err = resolve(&shared, "alpha", &config("preset = \"nope\"\n")).unwrap_err();
        assert!(
            err.to_string().contains("[projects.alpha.agent] preset"),
            "{err}"
        );
    }
}

#[cfg(test)]
mod claude_preset_tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rickyard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn an_account_file_inside_the_config_dir_is_not_mounted_alone() {
        let dir = scratch("with-account");
        std::fs::write(dir.join(".claude.json"), "{}").unwrap();
        let a = claude_preset_for(&dir);
        assert!(
            !a.mounts.iter().any(|m| m == "~/.claude.json"),
            "{:?}",
            a.mounts
        );
        assert_eq!(
            a.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some(dir.to_str().unwrap())
        );
    }

    #[test]
    fn a_home_level_account_file_is_still_mounted() {
        let dir = scratch("without-account");
        let a = claude_preset_for(&dir);
        assert!(
            a.mounts.iter().any(|m| m == "~/.claude.json"),
            "{:?}",
            a.mounts
        );
        assert!(!a.env.contains_key("CLAUDE_CONFIG_DIR"));
    }
}

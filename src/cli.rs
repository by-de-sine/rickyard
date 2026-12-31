//! The command line. `clap` owns the static half (verbs, flags, help); the
//! dynamic half (project and task names) is `rickyard complete`.

use anyhow::Result;
use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use std::path::PathBuf;

use crate::config::{self, Paths};
use crate::ui::{self, BIN};
use crate::{agent, cmd, resolve};

#[derive(Parser)]
#[command(
    name = BIN,
    version,
    about = "One git worktree per task, one containerised stack per worktree, one preview hostname per stack.",
    long_about = "One git worktree per task, one containerised stack per worktree, one preview \
                  hostname per stack, and a coding agent started where the toolchain is.\n\n\
                  Layout: <root>/<project>/{.bare, main/, <task>/}. Say as little as you can get \
                  away with: two names are exact, one name is a project or a task slug to find, \
                  zero names means the worktree you stand in."
)]
pub struct Cli {
    #[command(subcommand)]
    pub verb: Verb,
}

#[derive(Subcommand)]
pub enum Verb {
    /// Lay out a project: bare clone as .bare, main/ as the integration worktree; or start a new one
    Init(InitArgs),
    /// Start a task (or return to it): a worktree on a branch named after it
    Task(TaskArgs),
    /// List tasks with their git signals
    Ls(LsArgs),
    /// The task's preview URL, or every live preview
    Url(UrlArgs),
    /// Bring the task's stack up and watch it come up
    Up(UpArgs),
    /// Take the task's stack down (--destroy drops its volumes and route)
    Down(DownArgs),
    /// Restart the stack: the project's restart hook, else up again
    Restart(NamesArgs),
    /// Tail the task's logs: the project's logs hook, else log/*.log
    Logs(RawArgs),
    /// Run the project's test hook in the task
    Test(RawArgs),
    /// Open a shell, or run a command, in the task: its app container when it has one
    Sh(RawArgs),
    /// Start your default coding agent in the task, where the toolchain is; `rickyard <name>` starts
    /// the one configured under that name
    Agent(RawArgs),
    /// Copy a file (or stdin) to the terminal clipboard over OSC 52
    Copy(CopyArgs),
    /// Put finished tasks away: merged, abandoned or empty, never dirty or unpushed
    Reap(ReapArgs),
    /// Take a shelved task back
    Unreap(NamesArgs),
    /// Approve a worktree's .dev/ directory and compose files to execute
    Trust(TrustArgs),
    /// Set, list or remove your secrets without editing config; never shows a value
    Secret(SecretArgs),
    /// What of yours enters a task, and from where: secrets, carry list, agent, compose files
    Env(EnvArgs),
    /// Stop stacks nobody has used for a while; nothing is deleted, and `up` brings one back
    Sleep(SleepArgs),
    /// Sweep for what `reap` does not take: stray files, orphans, leftovers
    Doctor(DoctorArgs),
    /// Print `<project> <slug>` for the task the names (or this directory) mean
    Which(NamesArgs),
    /// Regenerate the router's config from the route records and reload it
    Sync,
    /// Bundle an HTML page and what it loads into one self-contained file
    Share(ShareArgs),
    /// Print completion candidates, or a shell completion script
    Complete(CompleteArgs),
    /// The detached launch worker (started by `up`)
    #[command(name = "_worker", hide = true)]
    Worker(WorkerArgs),
}

#[derive(Args)]
pub struct InitArgs {
    /// A git URL or a local path to clone, or a bare name for a new project
    #[arg(value_name = "URL|NAME")]
    pub source: String,
    /// Project name; default: the last path segment of the URL without .git
    #[arg(long)]
    pub name: Option<String>,
    /// New project: who owns the GitHub repository (default: the account `gh` is logged in as)
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
    /// New project: create the repository public (default private)
    #[arg(long, conflicts_with = "private")]
    pub public: bool,
    /// New project: create the repository private (the default)
    #[arg(long)]
    pub private: bool,
    /// New project: leave it local, with nowhere to push yet
    #[arg(long, conflicts_with_all = ["remote", "owner", "public", "private"])]
    pub no_remote: bool,
    /// New project: push to this existing, empty remote instead of creating one
    #[arg(long, value_name = "URL", conflicts_with_all = ["owner", "public", "private"])]
    pub remote: Option<String>,
}

#[derive(Args)]
pub struct TaskArgs {
    /// `<project> <slug>`, or `<slug>` from inside a project
    #[arg(value_name = "NAME", num_args = 1..=2)]
    pub names: Vec<String>,
    /// The branch, when it is not named like the slug (an existing one, local or on origin)
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Bring the stack up too, when the project has one (`[task] up = true` makes it the default)
    #[arg(long, overrides_with = "no_up")]
    pub up: bool,
    /// Leave the stack alone, whatever `[task] up` says
    #[arg(long, overrides_with = "up")]
    pub no_up: bool,
    /// End in a host shell in the worktree (`[task] shell = true` makes it the default at a terminal)
    #[arg(long, overrides_with = "no_shell")]
    pub shell: bool,
    /// No shell, whatever `[task] shell` says
    #[arg(long, overrides_with = "shell")]
    pub no_shell: bool,
}

#[derive(Args)]
pub struct UrlArgs {
    /// Every live preview, not only the project you stand in
    #[arg(long, short = 'a', conflicts_with = "names")]
    pub all: bool,
    /// `<project> <task>`, `<task>`, `<project>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
}

#[derive(Args)]
pub struct NamesArgs {
    /// `<project> <task>`, `<task>`, `<project>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
}

#[derive(Args)]
pub struct UpArgs {
    /// `<project> <task>`, `<task>`, `<project>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
    /// Start the launch and return; `up` again reattaches to watch it
    #[arg(long, short = 'd')]
    pub detach: bool,
}

#[derive(Args)]
pub struct DownArgs {
    /// `<project> <task>`, `<task>`, `<project>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
    /// Also drop the stack's volumes and its route record (never shared caches, never the worktree)
    #[arg(long)]
    pub destroy: bool,
}

#[derive(Args)]
pub struct LsArgs {
    /// Narrow to one project
    pub project: Option<String>,
    /// Machine-readable output (`format: 1`)
    #[arg(long)]
    pub json: bool,
    /// Skip fetching each project's base branch first (counts may be stale)
    #[arg(long)]
    pub no_fetch: bool,
    /// Include shelved tasks, which are otherwise left out of the table
    #[arg(long, short = 'a')]
    pub all: bool,
}

#[derive(Args)]
pub struct ReapArgs {
    /// Narrow to one project, or one task
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
    /// Only show what would be reaped
    #[arg(long)]
    pub list: bool,
    /// Reap without asking per row
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Delete, rather than shelve, what has sat on the shelf for --shelf-days and is still finished
    #[arg(long, conflicts_with = "destroy")]
    pub expired: bool,
    /// Delete finished tasks now, shelved or not: stack and volumes, worktree, merged branch
    #[arg(long)]
    pub destroy: bool,
    /// Days on the shelf before --expired applies (default 60, or [reap] shelf_days)
    #[arg(long, value_name = "DAYS")]
    pub shelf_days: Option<u64>,
    /// Days before a task with no commits counts as finished (default 0, or [reap] empty_after)
    #[arg(long, value_name = "DAYS")]
    pub empty_after: Option<u64>,
}

#[derive(Args)]
pub struct SleepArgs {
    /// Stop them; without it, only say what would be stopped
    #[arg(long)]
    pub apply: bool,
    /// Machine-readable output (`format: 1`)
    #[arg(long)]
    pub json: bool,
    /// Pick only the one stack that has been idle longest, even under the
    /// threshold (for a caller that needs memory back now)
    #[arg(long)]
    pub idlest: bool,
    /// Hours unused before a stack is stopped (default 8, or [sleep] idle_hours)
    #[arg(long, value_name = "HOURS")]
    pub idle_hours: Option<f64>,
}

#[derive(Args)]
pub struct DoctorArgs {
    /// Act on what was found, asking once per finding
    #[arg(long)]
    pub fix: bool,
    /// With --fix: do not ask
    #[arg(long, short = 'y', requires = "fix")]
    pub yes: bool,
    /// Skip fetching each project's base branch first (counts may be stale)
    #[arg(long)]
    pub no_fetch: bool,
}

#[derive(Args)]
pub struct ShareArgs {
    /// The HTML file to bundle
    pub file: PathBuf,
    /// The bundle's file name (default: the input's)
    pub name: Option<String>,
    /// Where to write it (default ~/share, or [share] dir)
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
}

/// Verbs whose line is read raw: names stop at the first option, and
/// everything after (past an optional `--`) belongs to the subcommand.
#[derive(Args)]
pub struct RawArgs {
    /// `[<project>] [<task>] [-- <args>...]`; names stop at the first option
    #[arg(value_name = "ARG", trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
    pub args: Vec<String>,
}

#[derive(Args)]
pub struct TrustArgs {
    /// `<project>` (its main/ worktree), `<project> <task>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
    /// Report the trust status and exit non-zero if untrusted; record nothing
    #[arg(long)]
    pub check: bool,
}

#[derive(Args)]
pub struct EnvArgs {
    /// `<project> <task>`, `<task>`, `<project>`, or nothing for where you stand
    #[arg(value_name = "NAME", num_args = 0..=2)]
    pub names: Vec<String>,
    /// Machine-readable output (`format: 1`)
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct SecretArgs {
    #[command(subcommand)]
    pub action: SecretAction,
}

#[derive(Subcommand)]
pub enum SecretAction {
    /// Store a secret's value, read from stdin or a prompt that does not echo
    Set(SecretNameArgs),
    /// Each secret a project's tasks get: layer, source, and how each task holds it
    Ls(SecretLsArgs),
    /// Remove a stored secret (env files keep what was seeded)
    Rm(SecretNameArgs),
}

#[derive(Args)]
pub struct SecretNameArgs {
    /// For every project's tasks, not one project's
    #[arg(long)]
    pub shared: bool,
    /// `[<project>] <NAME>`; the project is the one you stand in when omitted
    #[arg(value_name = "NAME", num_args = 1..=2, required = true)]
    pub names: Vec<String>,
}

#[derive(Args)]
pub struct SecretLsArgs {
    /// The project (default: the one you stand in; outside one, the shared layer)
    pub project: Option<String>,
}

#[derive(Args)]
pub struct CompleteArgs {
    /// One of: verbs, projects, tasks, names, line
    #[arg(value_name = "WHAT", required_unless_present = "shell")]
    pub what: Option<String>,
    /// `tasks`: only this project's. `line`: the index of the word being
    /// completed (1 is the verb), then every word after the command name
    #[arg(value_name = "ARG", trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
    pub rest: Vec<String>,
    /// Print a completion script for this shell instead
    #[arg(long, value_parser = ["bash", "zsh"])]
    pub shell: Option<String>,
}

#[derive(Args)]
pub struct CopyArgs {
    /// The file to copy; stdin when omitted
    pub file: Option<PathBuf>,
}

#[derive(Args)]
pub struct WorkerArgs {
    pub project: String,
    pub slug: String,
    /// `up`
    pub action: String,
}

pub fn run() -> Result<()> {
    let raw: Vec<String> = std::env::args().collect();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // not one of rickyard's own commands: it may be one of your agents
        Err(e) => match raw.get(1) {
            Some(word) if e.kind() == ErrorKind::InvalidSubcommand && !is_command(word) => {
                return start_agent(word, raw.get(2..).unwrap_or_default(), e)
            }
            _ => e.exit(),
        },
    };
    let paths = config::load()?;
    let ctx = context(&paths);
    match raw.get(1) {
        // `agent` knows whether the agent it hides is the one it starts
        Some(word) if word != "agent" => note_hidden(&paths, word),
        _ => {}
    }
    // Raw verbs see their line as typed: clap would swallow the `--` that
    // separates names from a command, and that separator is significant.
    let rest = || raw.get(2..).map(|s| s.to_vec()).unwrap_or_default();
    match cli.verb {
        Verb::Init(args) => cmd::init::run(&paths, args),
        Verb::Task(args) => cmd::task::run(&paths, &ctx, args),
        Verb::Ls(args) => cmd::ls::run(&paths, args),
        Verb::Url(args) => cmd::url::run(&paths, &ctx, args),
        Verb::Up(args) => cmd::up::run(&paths, &ctx, args),
        Verb::Down(args) => cmd::down::run(&paths, &ctx, args),
        Verb::Restart(args) => cmd::restart::run(&paths, &ctx, args),
        Verb::Logs(_) => cmd::logs::run(&paths, &ctx, &rest()),
        Verb::Test(_) => cmd::test::run(&paths, &ctx, &rest()),
        Verb::Sh(_) => cmd::sh::run(&paths, &ctx, &rest()),
        Verb::Agent(_) => cmd::agent::run(&paths, &ctx, None, &rest()),
        Verb::Copy(args) => cmd::copy::run(args),
        Verb::Reap(args) => cmd::reap::run(&paths, args),
        Verb::Unreap(args) => cmd::unreap::run(&paths, &ctx, args),
        Verb::Trust(args) => cmd::trust::run(&paths, &ctx, args),
        Verb::Secret(args) => cmd::secret::run(&paths, &ctx, args),
        Verb::Env(args) => cmd::env::run(&paths, &ctx, args),
        Verb::Sleep(args) => cmd::sleep::run(&paths, args),
        Verb::Doctor(args) => cmd::doctor::run(&paths, args),
        Verb::Which(args) => cmd::which::run(&ctx, args),
        Verb::Sync => cmd::sync::run(&paths),
        Verb::Share(args) => cmd::share::run(&paths, args),
        Verb::Complete(args) => cmd::complete::run(&paths, &ctx, args),
        Verb::Worker(args) => cmd::worker::run(&paths, &ctx, args),
    }
}

fn context(paths: &Paths) -> resolve::Ctx {
    resolve::Ctx {
        root: paths.root.clone(),
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

/// `agent/<name>` is an agent whatever its name; a command of rickyard's own
/// wins over a bare one.
const AGENT_PREFIX: &str = "agent/";

/// Is this word one of rickyard's own commands?
fn is_command(word: &str) -> bool {
    word == "help" || Cli::command().find_subcommand(word).is_some()
}

/// What to type to start the agent of this name.
pub fn agent_word(name: &str) -> String {
    // a name that itself starts like the prefix would lose that part
    if is_command(name) || name.starts_with(AGENT_PREFIX) {
        format!("{AGENT_PREFIX}{name}")
    } else {
        name.to_string()
    }
}

/// The agent a command word names, if one of that name is configured for any
/// project.
fn agent_named<'a>(paths: &Paths, word: &'a str) -> Option<&'a str> {
    let name = match word.strip_prefix(AGENT_PREFIX) {
        Some(name) => name,
        None if is_command(word) => return None,
        None => word,
    };
    agent::names(paths).contains_key(name).then_some(name)
}

/// Is this word a command that starts an agent?
pub fn is_agent(paths: &Paths, word: &str) -> bool {
    word == "agent" || agent_named(paths, word).is_some()
}

/// Every command that starts an agent by name, for `complete`. One named
/// after its command, not by the user, is left out where a command of
/// rickyard's own has the name: `agent` is how that one is started.
pub fn agent_words(paths: &Paths) -> Vec<String> {
    agent::names(paths)
        .into_iter()
        .filter(|(name, chosen)| *chosen || !is_command(name))
        .map(|(name, _)| agent_word(&name))
        .collect()
}

/// A command of rickyard's own ran and an agent has the same name: say how
/// that one is started. Only for a name the user chose.
pub fn note_hidden(paths: &Paths, word: &str) {
    if is_command(word) && agent::names(paths).get(word) == Some(&true) {
        ui::note(format!(
            "`{word}` is {BIN}'s own command; your agent of that name is `{BIN} {}`",
            agent_word(word)
        ));
    }
}

/// `<name> [<project>] [<task>] [-- args]`, for a word that is no command of
/// rickyard's own. `unknown` is what clap made of it.
fn start_agent(word: &str, rest: &[String], unknown: clap::Error) -> Result<()> {
    let paths = match config::load() {
        Ok(paths) => paths,
        Err(e) => {
            let _ = unknown.print();
            ui::note(format!("your config, where agents are named: {e:#}"));
            std::process::exit(unknown.exit_code());
        }
    };
    if let Some(name) = agent_named(&paths, word) {
        return cmd::agent::run(&paths, &context(&paths), Some(name), rest);
    }
    let name = word.strip_prefix(AGENT_PREFIX).unwrap_or(word);
    if agent::PRESETS.contains(&name) {
        eprintln!(
            "error: {name} is not one of your agents\n\n\
             To add it, put this in {}:\n\n    \
             [agents.{name}]\n    preset = \"{name}\"",
            paths.config_file.display()
        );
        std::process::exit(unknown.exit_code());
    }
    // clap's own error, with your agents among the commands it may suggest
    let mut cmd = Cli::command();
    for word in agent_words(&paths) {
        cmd = cmd.subcommand(clap::Command::new(leak(word)));
    }
    match cmd.try_get_matches_from(std::env::args_os()) {
        Err(e) => e.exit(),
        Ok(_) => unknown.exit(),
    }
}

/// clap keeps names for the life of the process, and so may these.
fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

/// Every user-facing verb name, from the one definition, for `complete verbs`.
pub fn verbs() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| c.get_name().to_string())
        .collect()
}

/// The long flags a verb takes, or one of its actions (`secret set`), from
/// the one definition, for `complete line`.
pub fn flags(verb: &str, action: Option<&str>) -> Vec<String> {
    let cmd = Cli::command();
    cmd.find_subcommand(verb)
        .and_then(|c| match action {
            Some(a) if c.has_subcommands() => c.find_subcommand(a).cloned(),
            _ => Some(c.clone()),
        })
        .map(|c| {
            c.get_arguments()
                .filter_map(|a| a.get_long())
                .filter(|l| !["help", "version"].contains(l))
                .map(|l| format!("--{l}"))
                .collect()
        })
        .unwrap_or_default()
}

pub fn print_help(verb: &str) -> Result<()> {
    let mut cmd = Cli::command();
    if let Some(sub) = cmd.find_subcommand_mut(verb) {
        sub.print_help()?;
    }
    Ok(())
}

/// `agent`'s help, as it reads for the agent of this name.
pub fn print_agent_help(name: &str) -> Result<()> {
    if let Some(sub) = Cli::command().find_subcommand("agent") {
        sub.clone()
            .bin_name(format!("{BIN} {}", agent_word(name)))
            .about(leak(format!(
                "Start {name}, one of your agents, in the task, where the toolchain is"
            )))
            .print_help()?;
    }
    Ok(())
}

/// Names stop at the first `-` option; everything after belongs to the
/// subcommand. At most two names (`<project> <task>`); a leading `--` in the
/// rest is the separator, not an argument.
pub fn split_names(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut i = 0;
    while i < args.len() && names.len() < 2 && !args[i].starts_with('-') {
        names.push(args[i].clone());
        i += 1;
    }
    let mut rest = args[i..].to_vec();
    if rest.first().map(String::as_str) == Some("--") {
        rest.remove(0);
    }
    (names, rest)
}

/// `-h`/`--help` typed as the first raw argument.
pub fn wants_help(args: &[String]) -> bool {
    matches!(args.first().map(String::as_str), Some("-h" | "--help"))
}

#[cfg(test)]
mod tests {
    use super::split_names;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn names_stop_at_the_first_option() {
        assert_eq!(split_names(&s(&[])), (s(&[]), s(&[])));
        assert_eq!(split_names(&s(&["p", "t"])), (s(&["p", "t"]), s(&[])));
        assert_eq!(
            split_names(&s(&["t", "--resume"])),
            (s(&["t"]), s(&["--resume"]))
        );
        assert_eq!(
            split_names(&s(&["p", "t", "--", "ls", "-la"])),
            (s(&["p", "t"]), s(&["ls", "-la"]))
        );
        assert_eq!(split_names(&s(&["--", "pwd"])), (s(&[]), s(&["pwd"])));
        assert_eq!(
            split_names(&s(&["p", "t", "make", "-j"])),
            (s(&["p", "t"]), s(&["make", "-j"]))
        );
    }
}

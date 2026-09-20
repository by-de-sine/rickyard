//! The command line. `clap` owns the static half (verbs, flags, help); the
//! dynamic half (project and task names) is `offshoot complete`.

use anyhow::Result;
use clap::{Args, CommandFactory, Parser, Subcommand};
use std::path::PathBuf;

use crate::{cmd, config, resolve, ui::BIN};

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
    /// Lay out a project: bare clone as .bare, main/ as the integration worktree
    Init(InitArgs),
    /// Start a task (or return to it): a worktree on a branch named after it
    Task(TaskArgs),
    /// List tasks with their git signals
    Ls(LsArgs),
    /// Open a shell, or run a command, in a task's worktree
    Sh(ShArgs),
    /// Record a project's .dev/ directory as trusted to execute
    Trust(TrustArgs),
    /// Print completion candidates, or a shell completion script
    Complete(CompleteArgs),
}

#[derive(Args)]
pub struct InitArgs {
    /// Git URL, or a local path, to clone
    pub url: String,
    /// Project name; default: the last path segment of the URL without .git
    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Args)]
pub struct TaskArgs {
    /// `<project> <slug>`, or `<slug>` from inside a project
    #[arg(value_name = "NAME", num_args = 1..=2)]
    pub names: Vec<String>,
}

#[derive(Args)]
pub struct LsArgs {
    /// Narrow to one project
    pub project: Option<String>,
    /// Machine-readable output (`format: 1`)
    #[arg(long)]
    pub json: bool,
    /// Fetch each project's base branch first, so ahead/behind is current
    #[arg(long)]
    pub fetch: bool,
}

#[derive(Args)]
pub struct ShArgs {
    /// `[<project>] [<task>] [-- <command>...]`; names stop at the first option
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
pub struct CompleteArgs {
    /// One of: verbs, projects, tasks, names
    #[arg(value_name = "WHAT", required_unless_present = "shell")]
    pub what: Option<String>,
    /// For `tasks`: only this project's
    pub project: Option<String>,
    /// Print a completion script for this shell instead
    #[arg(long, value_parser = ["bash", "zsh"])]
    pub shell: Option<String>,
}

pub fn run() -> Result<()> {
    let raw: Vec<String> = std::env::args().collect();
    let cli = Cli::parse();
    let paths = config::load()?;
    let ctx = resolve::Ctx {
        root: paths.root.clone(),
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    match cli.verb {
        Verb::Init(args) => cmd::init::run(&paths, args),
        Verb::Task(args) => cmd::task::run(&paths, &ctx, args),
        Verb::Ls(args) => cmd::ls::run(&paths, args),
        // `sh` sees its line raw: clap would swallow the `--` that separates
        // names from a command, and that separator is significant.
        Verb::Sh(_) => cmd::sh::run(
            &ctx,
            ShArgs {
                args: raw[2..].to_vec(),
            },
        ),
        Verb::Trust(args) => cmd::trust::run(&paths, &ctx, args),
        Verb::Complete(args) => cmd::complete::run(&paths, args),
    }
}

/// Every verb name, from the one definition, for `complete verbs`.
pub fn verbs() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect()
}

pub fn print_help(verb: &str) -> Result<()> {
    let mut cmd = Cli::command();
    if let Some(sub) = cmd.find_subcommand_mut(verb) {
        sub.print_help()?;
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

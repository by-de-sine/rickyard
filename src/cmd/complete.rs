//! `complete <what> [project]` prints candidates, one per line, from the
//! same source every shell uses, so bash and zsh completion cannot drift.
//! `complete line <n> <word>...` is the whole table: which verb takes which
//! list at which position, answered for the word being typed, so the
//! scripts below hold no rules and never need reinstalling when they change.
//! `complete --shell <bash|zsh>` prints a script that calls it.

use anyhow::{bail, Result};
use std::collections::BTreeSet;

use crate::cli::{self, CompleteArgs};
use crate::config::Paths;
use crate::layout;
use crate::resolve::{self, Ctx};
use crate::ui::BIN;

/// What a shell cannot ask `rickyard` for: a file name.
pub const FILE: &str = ":file";

pub fn run(paths: &Paths, ctx: &Ctx, args: CompleteArgs) -> Result<()> {
    if let Some(shell) = args.shell.as_deref() {
        print!("{}", script(shell));
        return Ok(());
    }
    let what = args.what.unwrap_or_default();
    let lines: Vec<String> = match what.as_str() {
        "verbs" => commands(paths),
        "projects" => project_names(paths)?,
        "tasks" => task_slugs(paths, args.rest.first().map(String::as_str))?,
        "line" => {
            let n = args.rest.first().and_then(|n| n.parse::<usize>().ok());
            match n {
                Some(n) if n >= 1 => line(paths, ctx, n, &args.rest[1..])?,
                _ => bail!("complete line: <n> is the index of the word being completed, from 1"),
            }
        }
        "names" => {
            let mut set: BTreeSet<String> = project_names(paths)?.into_iter().collect();
            set.extend(task_slugs(paths, None)?);
            set.into_iter().collect()
        }
        other => {
            bail!("unknown candidate set {other:?}; one of verbs, projects, tasks, names, line")
        }
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// What the words typed so far say about the one being typed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Typed {
    verb: String,
    /// Positional words so far, options and the values they take set aside.
    names: Vec<String>,
    /// The cursor is on the value of this option.
    awaiting: Option<String>,
    /// `--all` was typed.
    all: bool,
    /// `--shared` was typed.
    shared: bool,
    /// An option or `--` came before the cursor.
    options_began: bool,
    cur: String,
}

/// Options that take a value, by name: the next word is theirs.
const VALUED: &[&str] = &[
    "--branch",
    "--name",
    "--owner",
    "--remote",
    "--shelf-days",
    "--empty-after",
    "--idle-hours",
    "--dir",
];

fn parse_line(n: usize, words: &[String]) -> Typed {
    let mut t = Typed {
        verb: words.first().cloned().unwrap_or_default(),
        cur: words.get(n - 1).cloned().unwrap_or_default(),
        ..Default::default()
    };
    let mut prev: Option<&str> = None;
    for w in words.iter().take(n.saturating_sub(1)).skip(1) {
        if prev.take().is_some() {
            continue;
        }
        if w == "--all" || w == "-a" {
            t.all = true;
        }
        if w == "--shared" {
            t.shared = true;
        }
        if w.starts_with('-') {
            t.options_began = true;
            if VALUED.contains(&w.as_str()) {
                prev = Some(w);
            }
        } else {
            t.names.push(w.clone());
        }
    }
    t.awaiting = prev.map(str::to_string);
    t
}

/// Candidates for word `n` (1 is the verb) of the line after the command name.
fn line(paths: &Paths, ctx: &Ctx, n: usize, words: &[String]) -> Result<Vec<String>> {
    if n == 1 {
        return Ok(commands(paths));
    }
    let t = parse_line(n, words);
    let agent = cli::is_agent(paths, &t.verb);
    let raw = agent || matches!(t.verb.as_str(), "sh" | "logs" | "test");
    // everything after the first option of a raw verb is the subcommand's,
    // `--branch` included: `sh alpha -- tool --branch <Tab>` is `tool`'s
    if raw && t.options_began {
        return Ok(Vec::new());
    }
    if let Some(opt) = &t.awaiting {
        return Ok(match opt.as_str() {
            "--branch" => branches(paths, ctx, &t.names)?,
            "--dir" => vec![FILE.to_string()],
            _ => Vec::new(), // free text
        });
    }
    if t.cur.starts_with('-') {
        return Ok(cli::flags(&t.verb, t.names.first().map(String::as_str)));
    }
    let first = || -> Result<Vec<String>> {
        // a project, or any task slug: `agent fix-login` is as complete as `agent acme fix-login`
        let mut set: BTreeSet<String> = project_names(paths)?.into_iter().collect();
        set.extend(task_slugs(paths, None)?);
        Ok(set.into_iter().collect())
    };
    let second = |t: &Typed| -> Result<Vec<String>> {
        match layout::project(&paths.root, &t.names[0]) {
            Some(_) => task_slugs(paths, Some(&t.names[0])),
            None => Ok(Vec::new()),
        }
    };
    Ok(match t.verb.as_str() {
        // an agent by name takes what `agent` takes
        _ if agent => match t.names.len() {
            0 => first()?,
            1 => second(&t)?,
            _ => Vec::new(),
        },
        "init" if t.names.is_empty() => vec![FILE.to_string()],
        "copy" if t.names.is_empty() => vec![FILE.to_string()],
        "share" if t.names.is_empty() => vec![FILE.to_string()],
        // `task` takes its project from where you stand and never from a scan,
        // so the slugs worth offering are this project's, to resume one;
        // anyone else's would be a new task here that happens to share a name
        "task" => match t.names.len() {
            0 => {
                let mut out = project_names(paths)?;
                if let Some(p) = resolve::current_project(ctx) {
                    out.extend(task_slugs(paths, Some(&p.name))?);
                }
                out
            }
            1 => second(&t)?,
            _ => Vec::new(),
        },
        "ls" if t.names.is_empty() => project_names(paths)?,
        // `secret <action> [<project> | --shared] <NAME>`: a name to remove
        // is one stored, and `--shared` stands where the project would
        "secret" => match (t.names.as_slice(), t.shared) {
            ([], _) => ["set", "ls", "rm"].map(String::from).to_vec(),
            ([action], true) if action == "rm" => crate::secrets::stored_names(paths, None),
            ([_], false) => project_names(paths)?,
            ([action, project], false) if action == "rm" => {
                crate::secrets::stored_names(paths, Some(project))
            }
            _ => Vec::new(),
        },
        // `url --all` refuses names, so after it there is nothing to offer
        "url" if t.all => Vec::new(),
        "url" | "up" | "down" | "restart" | "logs" | "test" | "sh" | "reap" | "unreap"
        | "trust" | "which" | "env" => match t.names.len() {
            0 => first()?,
            1 => second(&t)?,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    })
}

/// The first word: rickyard's own commands, then your agents.
fn commands(paths: &Paths) -> Vec<String> {
    let mut out = cli::verbs();
    out.extend(cli::agent_words(paths));
    out
}

/// The branches a task could resume: the project's, local and on origin.
fn branches(paths: &Paths, ctx: &Ctx, names: &[String]) -> Result<Vec<String>> {
    // `task <project> <slug>`, or `task <slug>` in the project you stand in; a
    // lone project name, from outside any project, is the only way to name one
    let project = match names {
        [pname, _] => layout::project(&paths.root, pname),
        [one] => resolve::current_project(ctx).or_else(|| layout::project(&paths.root, one)),
        _ => resolve::current_project(ctx),
    };
    let Some(project) = project else {
        return Ok(Vec::new());
    };
    let refs = crate::git::probe(
        &project.bare(),
        &[
            "for-each-ref",
            "--format=%(refname:lstrip=2)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .unwrap_or_default();
    let set: BTreeSet<String> = refs
        .lines()
        .map(|r| r.strip_prefix("origin/").unwrap_or(r).to_string())
        .filter(|r| !["HEAD", "origin", "main", "master"].contains(&r.as_str()))
        .collect();
    Ok(set.into_iter().collect())
}

fn project_names(paths: &Paths) -> Result<Vec<String>> {
    Ok(layout::projects(&paths.root)?
        .into_iter()
        .map(|p| p.name)
        .collect())
}

fn task_slugs(paths: &Paths, project: Option<&str>) -> Result<Vec<String>> {
    let projects = match project {
        Some(name) => layout::project(&paths.root, name).into_iter().collect(),
        None => layout::projects(&paths.root)?,
    };
    let mut set = BTreeSet::new();
    for p in projects {
        for t in p.tasks()? {
            set.insert(t.slug);
        }
    }
    Ok(set.into_iter().collect())
}

fn script(shell: &str) -> String {
    match shell {
        "bash" => format!(
            r#"# bash completion for {BIN}. It holds no rules: every candidate comes from
# `{BIN} complete line`, which is the only copy of which verb takes what.
_{BIN}() {{
    local cur="${{COMP_WORDS[COMP_CWORD]}}" out
    out=$({BIN} complete line "$COMP_CWORD" "${{COMP_WORDS[@]:1}}" 2>/dev/null) || return 0
    COMPREPLY=()
    if [ "$out" = "{FILE}" ]; then
        compopt -o filenames 2>/dev/null
        mapfile -t COMPREPLY < <(compgen -f -- "$cur")   # a file name may hold spaces
    else
        # Not `compgen -W "$out"`: that expands what it is given, and a branch
        # may be named `$(anything)`. Lines are read and prefix-matched as text,
        # and inserted quoted.
        local line
        while IFS= read -r line; do
            [ -n "$line" ] && [[ "$line" == "$cur"* ]] && COMPREPLY+=( "$(printf '%q' "$line")" )
        done <<< "$out"
    fi
}}
complete -F _{BIN} {BIN}
"#
        ),
        "zsh" => format!(
            r#"#compdef {BIN}
# zsh completion for {BIN}. It holds no rules: every candidate comes from
# `{BIN} complete line`, which is the only copy of which verb takes what.
_{BIN}() {{
    local out
    local -a cands
    out=$({BIN} complete line $((CURRENT - 1)) "${{(@)words[2,-1]}}" 2>/dev/null) || return 0
    if [[ $out == "{FILE}" ]]; then
        _files
        return
    fi
    cands=(${{(f)out}})
    compadd -a cands
}}
compdef _{BIN} {BIN}
"#
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn options_and_their_values_are_set_aside() {
        let t = parse_line(4, &w(&["reap", "--yes", "alpha", ""]));
        assert_eq!(t.names, w(&["alpha"]));
        assert_eq!(t.cur, "");
        assert!(t.awaiting.is_none() && t.options_began);
        let t = parse_line(3, &w(&["task", "--branch", ""]));
        assert_eq!(t.awaiting.as_deref(), Some("--branch"));
        let t = parse_line(5, &w(&["task", "alpha", "--branch", "fix/x", ""]));
        assert_eq!(t.names, w(&["alpha"]));
        assert!(t.awaiting.is_none());
        assert!(parse_line(4, &w(&["url", "--all", "x", ""])).all);
    }
}

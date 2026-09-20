//! `complete <what> [project]` prints candidates, one per line, from the
//! same source every shell uses, so bash and zsh completion cannot drift.
//! `complete --shell <bash|zsh>` prints a script that calls it.

use anyhow::{bail, Result};
use std::collections::BTreeSet;

use crate::cli::{self, CompleteArgs};
use crate::config::Paths;
use crate::layout;
use crate::ui::BIN;

pub fn run(paths: &Paths, args: CompleteArgs) -> Result<()> {
    if let Some(shell) = args.shell.as_deref() {
        print!("{}", script(shell));
        return Ok(());
    }
    let what = args.what.unwrap_or_default();
    let lines: Vec<String> = match what.as_str() {
        "verbs" => cli::verbs(),
        "projects" => project_names(paths)?,
        "tasks" => task_slugs(paths, args.project.as_deref())?,
        "names" => {
            let mut set: BTreeSet<String> = project_names(paths)?.into_iter().collect();
            set.extend(task_slugs(paths, None)?);
            set.into_iter().collect()
        }
        other => bail!("unknown candidate set {other:?}; one of verbs, projects, tasks, names"),
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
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
            r#"# bash completion for {BIN}; candidates come from `{BIN} complete`
_{BIN}() {{
    local cur="${{COMP_WORDS[COMP_CWORD]}}" words
    case "$COMP_CWORD" in
        1) words=$({BIN} complete verbs) ;;
        2) words=$({BIN} complete names) ;;
        3) words=$({BIN} complete tasks "${{COMP_WORDS[2]}}") ;;
        *) return 0 ;;
    esac
    COMPREPLY=( $(compgen -W "$words" -- "$cur") )
}}
complete -F _{BIN} {BIN}
"#
        ),
        "zsh" => format!(
            r#"#compdef {BIN}
# zsh completion for {BIN}; candidates come from `{BIN} complete`
_{BIN}() {{
    local -a cands
    case $CURRENT in
        2) cands=(${{(f)"$({BIN} complete verbs)"}}) ;;
        3) cands=(${{(f)"$({BIN} complete names)"}}) ;;
        4) cands=(${{(f)"$({BIN} complete tasks $words[3])"}}) ;;
        *) return 0 ;;
    esac
    compadd -a cands
}}
compdef _{BIN} {BIN}
"#
        ),
        _ => String::new(),
    }
}

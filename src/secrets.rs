//! Credential seeding. Secret names and sources are the user's, never the
//! manifest's: `[projects.<name>.secrets] GH_TOKEN = "env:MY_TOKEN"` or
//! `= "file:github"` in user config. Only names listed there are ever read;
//! the ambient environment is never scanned. The manifest may declare what
//! it needs so the tool can say what is missing, but a declaration reads
//! nothing. Seeded once into a task's env file, never overwritten.

use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use crate::config::Paths;
use crate::ui::{self, BIN};

pub struct Seed {
    pub name: String,
    pub source: String,
    pub value: String,
}

/// Resolve every configured secret for the project. A source that cannot
/// be read is an error naming it, never a silent skip.
pub fn resolve(paths: &Paths, project: &str) -> Result<Vec<Seed>> {
    let config = paths.project_config(project);
    let mut out = Vec::new();
    for (name, source) in &config.secrets {
        let value = match source.split_once(':') {
            Some(("env", var)) => std::env::var(var)
                .map_err(|_| anyhow!("secret {name} for {project}: environment variable {var} is not set"))?,
            Some(("file", file)) => {
                let path = if Path::new(file).is_absolute() {
                    Path::new(file).to_path_buf()
                } else {
                    paths.config_dir.join("secrets").join(file)
                };
                std::fs::read_to_string(&path)
                    .with_context(|| format!("secret {name} for {project}: reading {}", path.display()))?
                    .trim()
                    .to_string()
            }
            _ => bail!(
                "secret {name} for {project}: source {source:?} must be env:<VAR> or file:<name-or-path>"
            ),
        };
        out.push(Seed {
            name: name.clone(),
            source: source.clone(),
            value,
        });
    }
    Ok(out)
}

/// The first seed into a project's first task prints each name and its
/// source and asks once; later tasks seed silently. Records the yes in state.
pub fn confirm_first(paths: &Paths, project: &str, seeds: &[Seed]) -> Result<()> {
    if seeds.is_empty() {
        return Ok(());
    }
    let marker = paths.state.join("seeded").join(project);
    if marker.exists() {
        return Ok(());
    }
    ui::step(format!(
        "first stack for {project}; these secrets will be seeded into its tasks' env files:"
    ));
    for s in seeds {
        ui::note(format!("{}  from {}", s.name, s.source));
    }
    if ui::yes_from_env() {
        ui::note("(DEV_YES)");
    } else {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            bail!(
                "seeding needs a yes the first time; rerun with DEV_YES=1, or in a terminal \
                 (edit [projects.{project}.secrets] in your config to change what is seeded)"
            );
        }
        eprint!("Seed them? [Y/n] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        if !matches!(line.trim(), "" | "y" | "Y" | "yes") {
            bail!("not seeding; edit [projects.{project}.secrets] in your config and rerun `{BIN} up`");
        }
    }
    std::fs::create_dir_all(marker.parent().unwrap())?;
    std::fs::write(&marker, "")?;
    Ok(())
}

//! Credential seeding. Secret names and sources are the user's, never the
//! manifest's, in two layers of user config: `[secrets]` for every
//! project's tasks, and `[projects.<name>.secrets]` for one project's, on
//! top and winning by name. A source is `env:MY_TOKEN` or `file:github`.
//! Only names listed there are ever read; the ambient environment is never
//! scanned. The manifest may declare what it needs so the tool can say what
//! is missing, but a declaration reads nothing. Seeded once into a task's
//! env file, never overwritten.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use crate::config::{Layer, Paths};
use crate::ui::{self, BIN};

/// A secret as config declares it: no value read yet.
#[derive(Debug, Clone)]
pub struct Secret {
    pub name: String,
    pub source: String,
    pub layer: Layer,
}

pub struct Seed {
    pub secret: Secret,
    pub value: String,
}

impl Secret {
    /// Where it comes from, for a person: `env:MY_TOKEN (shared)`.
    pub fn origin(&self) -> String {
        format!("{} ({})", self.source, self.layer.word())
    }

    /// The table it is declared in, for a message that names it.
    fn table(&self, project: &str) -> String {
        match self.layer {
            Layer::Shared => "[secrets]".to_string(),
            Layer::Project => format!("[projects.{project}.secrets]"),
        }
    }

    /// Read the value from its source. A source that cannot be read is an
    /// error naming it, never a silent skip.
    pub fn read(&self, paths: &Paths, project: &str) -> Result<String> {
        let (name, source) = (&self.name, &self.source);
        let table = self.table(project);
        match source.split_once(':') {
            Some(("env", var)) => std::env::var(var).map_err(|_| {
                anyhow!("secret {name} ({table}): environment variable {var} is not set")
            }),
            Some(("file", file)) => {
                let path = if Path::new(file).is_absolute() {
                    Path::new(file).to_path_buf()
                } else {
                    paths.config_dir.join("secrets").join(file)
                };
                Ok(std::fs::read_to_string(&path)
                    .with_context(|| {
                        format!("secret {name} ({table}): reading {}", path.display())
                    })?
                    .trim()
                    .to_string())
            }
            _ => bail!(
                "secret {name} ({table}): source {source:?} must be env:<VAR> or file:<name-or-path>"
            ),
        }
    }
}

/// Every secret a project's tasks get: the shared layer, then the project's
/// own, which replaces a name the two share. By name, in order.
pub fn declared(paths: &Paths, project: &str) -> Vec<Secret> {
    let mut out: BTreeMap<String, Secret> = BTreeMap::new();
    let layers = [
        (Layer::Shared, paths.user.secrets.clone()),
        (Layer::Project, paths.project_config(project).secrets),
    ];
    for (layer, table) in layers {
        for (name, source) in table {
            out.insert(
                name.clone(),
                Secret {
                    name,
                    source,
                    layer,
                },
            );
        }
    }
    out.into_values().collect()
}

/// Read every secret the project's tasks get. The first that cannot be read
/// is the error.
pub fn resolve(paths: &Paths, project: &str) -> Result<Vec<Seed>> {
    declared(paths, project)
        .into_iter()
        .map(|secret| {
            let value = secret.read(paths, project)?;
            Ok(Seed { secret, value })
        })
        .collect()
}

/// The first seed into a project's first task prints each name and its
/// source and asks once; later tasks seed silently. Records the yes in state.
pub fn confirm_first(paths: &Paths, project: &str, secrets: &[Secret]) -> Result<()> {
    if secrets.is_empty() {
        return Ok(());
    }
    let marker = paths.state.join("seeded").join(project);
    if marker.exists() {
        return Ok(());
    }
    ui::step(format!(
        "first stack for {project}; these secrets will be seeded into its tasks' env files:"
    ));
    for s in secrets {
        ui::note(format!("{}  from {}", s.name, s.origin()));
    }
    let edit = format!("edit [secrets] or [projects.{project}.secrets] in your config");
    if ui::yes_from_env() {
        ui::note("(DEV_YES)");
    } else {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            bail!(
                "seeding needs a yes the first time; rerun with DEV_YES=1, or in a terminal \
                 ({edit} to change what is seeded)"
            );
        }
        eprint!("Seed them? [Y/n] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        if !matches!(line.trim(), "" | "y" | "Y" | "yes") {
            bail!("not seeding; {edit} and rerun `{BIN} up`");
        }
    }
    std::fs::create_dir_all(marker.parent().unwrap())?;
    std::fs::write(&marker, "")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProjectConfig, UserConfig};

    fn paths(shared: &[(&str, &str)], project: &[(&str, &str)]) -> Paths {
        let map = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let mut user = UserConfig {
            secrets: map(shared),
            ..Default::default()
        };
        user.projects.insert(
            "alpha".to_string(),
            ProjectConfig {
                secrets: map(project),
                ..Default::default()
            },
        );
        Paths {
            root: "/nowhere".into(),
            state: "/nowhere".into(),
            config_dir: "/nowhere".into(),
            user,
        }
    }

    #[test]
    fn a_project_replaces_a_shared_name_and_adds_its_own() {
        let p = paths(
            &[("CRM", "file:crm"), ("TOKEN", "env:SHARED")],
            &[("TOKEN", "env:ALPHA"), ("TRACKER", "file:alpha/tracker")],
        );
        let got: Vec<(String, String, Layer)> = declared(&p, "alpha")
            .into_iter()
            .map(|s| (s.name, s.source, s.layer))
            .collect();
        assert_eq!(
            got,
            vec![
                ("CRM".into(), "file:crm".into(), Layer::Shared),
                ("TOKEN".into(), "env:ALPHA".into(), Layer::Project),
                (
                    "TRACKER".into(),
                    "file:alpha/tracker".into(),
                    Layer::Project
                ),
            ]
        );
        // another project gets the shared layer and nothing of alpha's
        let names: Vec<String> = declared(&p, "beta")
            .into_iter()
            .map(|s| format!("{} {}", s.name, s.source))
            .collect();
        assert_eq!(names, vec!["CRM file:crm", "TOKEN env:SHARED"]);
    }
}

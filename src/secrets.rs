//! Credential seeding. Secret names and sources are the user's, never the
//! manifest's, in two layers of user config: `[secrets]` for every
//! project's tasks, and `[projects.<name>.secrets]` for one project's, on
//! top and winning by name. A source is `env:MY_TOKEN` or `file:github`.
//!
//! `secret set` stores a value without a config line, in
//! `<config>/secrets/<project>/<NAME>` (`_shared` for the shared layer; no
//! project name starts with `_`). A file there whose name reads as a
//! variable (capitals, digits, underscores) is a secret of that layer, as
//! if `NAME = "file:<project>/NAME"` were written; within a layer a config
//! line for the same name wins. So only names in the user's config or in
//! rickyard's own secrets directory are ever read; the ambient environment
//! is never scanned. The manifest may declare what it needs so the tool can
//! say what is missing, but a declaration reads nothing.
//!
//! A secret reaches a task two ways. `up` seeds it into the task's env file
//! (`seed`), and on a later `up` brings a rotated source's new value in,
//! but never overwrites what rickyard did not write: a record per task of a
//! hash of each value seeded says which values are still its own. And `sh`
//! and `agent` read it fresh into the session's environment
//! (`for_session`).

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::config::{Layer, Paths};
use crate::envfile;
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

/// The stored secrets' directory for a layer: `_shared`, or the project's.
pub fn store_dir(paths: &Paths, project: Option<&str>) -> PathBuf {
    paths
        .config_dir
        .join("secrets")
        .join(project.unwrap_or(SHARED_STORE))
}

const SHARED_STORE: &str = "_shared";

/// A name `secret set` takes and a stored file is read as: what a shell
/// would take as a variable, in capitals, so a source file of another name
/// kept beside them for a config line is never mistaken for one.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// The names `secret set` stored for a layer (`None`: the shared one).
pub fn stored_names(paths: &Paths, project: Option<&str>) -> Vec<String> {
    stored(paths, project).into_keys().collect()
}

/// The secrets stored for a layer, name -> source, as config would say them.
fn stored(paths: &Paths, project: Option<&str>) -> BTreeMap<String, String> {
    let layer = project.unwrap_or(SHARED_STORE);
    let Ok(rd) = std::fs::read_dir(store_dir(paths, project)) else {
        return BTreeMap::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| valid_name(name))
        .map(|name| {
            let source = format!("file:{layer}/{name}");
            (name, source)
        })
        .collect()
}

/// One layer's secrets: what is stored for it, then its config table, whose
/// line for a name wins over a stored value of the same name.
fn layer(paths: &Paths, project: Option<&str>) -> Vec<Secret> {
    let (layer, table) = match project {
        None => (Layer::Shared, paths.user.secrets.clone()),
        Some(p) => (Layer::Project, paths.project_config(p).secrets),
    };
    let mut out = stored(paths, project);
    out.extend(table);
    out.into_iter()
        .map(|(name, source)| Secret {
            name,
            source,
            layer,
        })
        .collect()
}

/// What every project's tasks get, by name.
pub fn shared(paths: &Paths) -> Vec<Secret> {
    layer(paths, None)
}

/// Every secret a project's tasks get: the shared layer, then the project's
/// own, which replaces a name the two share. By name, in order.
pub fn declared(paths: &Paths, project: &str) -> Vec<Secret> {
    let mut out: BTreeMap<String, Secret> = BTreeMap::new();
    for secret in layer(paths, None)
        .into_iter()
        .chain(layer(paths, Some(project)))
    {
        out.insert(secret.name.clone(), secret);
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

/// Where a key in a task's env file stands against its secret's source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Held {
    /// Not there, or there but empty (a template's placeholder): `up` seeds it.
    #[serde(rename = "not-seeded")]
    Absent,
    /// The source's value.
    #[serde(rename = "seeded")]
    Current,
    /// What rickyard seeded, and the source has moved on: `up` updates it.
    Stale,
    /// Something rickyard did not write: kept, whatever the source says.
    HandEdited,
}

impl Held {
    pub fn word(self) -> &'static str {
        match self {
            Held::Absent => "not seeded",
            Held::Current => "seeded",
            Held::Stale => "stale",
            Held::HandEdited => "hand-edited",
        }
    }
}

/// What rickyard knows of one key it seeded into one task's env file.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    /// A hash of the value it wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seeded: Option<String>,
    /// A hash of the hand-edited value it last said it was keeping, so that
    /// is said once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told: Option<String>,
}

fn hash(value: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A task's record of what was seeded. It lives in the state directory, not
/// the task's own state directory, because the env file it describes
/// outlives `down --destroy`; `reap` removes it with the task.
pub fn record_path(paths: &Paths, project: &str, slug: &str) -> PathBuf {
    paths
        .state
        .join("seeds")
        .join(format!("{project}--{slug}.json"))
}

fn read_record(path: &Path) -> BTreeMap<String, Mark> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Where the env file's `current` value stands against the source's.
fn judge(current: Option<&str>, mark: Option<&Mark>, source: &str) -> Held {
    let Some(current) = current.filter(|v| !v.is_empty()) else {
        return Held::Absent;
    };
    let have = hash(current);
    if have == hash(source) {
        Held::Current
    } else if mark.and_then(|m| m.seeded.as_deref()) == Some(have.as_str()) {
        Held::Stale
    } else {
        Held::HandEdited
    }
}

/// One task's env file and its record, read once, to say where each of a
/// project's secrets stands in it.
pub struct TaskSeeds {
    present: BTreeMap<String, String>,
    record: BTreeMap<String, Mark>,
}

impl TaskSeeds {
    pub fn read(paths: &Paths, project: &str, slug: &str, env_path: &Path) -> TaskSeeds {
        TaskSeeds {
            present: envfile::read(env_path),
            record: read_record(&record_path(paths, project, slug)),
        }
    }

    /// Where `name` stands, given its source's `value` now.
    pub fn held(&self, name: &str, value: &str) -> Held {
        judge(
            self.present.get(name).map(String::as_str),
            self.record.get(name),
            value,
        )
    }
}

/// Seed a task's env file. A key that is absent (or an empty placeholder) is
/// written. A key that still holds what rickyard seeded, when the source
/// now says something else, is updated and named. A key edited by hand is
/// kept, and named once. A key with no record that already holds the
/// source's value is adopted silently: every task seeded before there was a
/// record. `file` is the env file's name, for the messages.
pub fn seed(
    paths: &Paths,
    project: &str,
    slug: &str,
    env_path: &Path,
    file: &str,
    seeds: &[Seed],
) -> Result<()> {
    if seeds.is_empty() {
        return Ok(());
    }
    let present = envfile::read(env_path);
    let path = record_path(paths, project, slug);
    let before = read_record(&path);
    let mut record = before.clone();
    let mut writes: Vec<(String, String)> = Vec::new();
    let mut said: Vec<String> = Vec::new();
    for s in seeds {
        let name = &s.secret.name;
        let current = present.get(name).map(String::as_str);
        let mark = record.entry(name.clone()).or_default();
        match judge(current, Some(mark), &s.value) {
            Held::Absent => {
                writes.push((name.clone(), s.value.clone()));
                said.push(format!("seeded {name} from {}", s.secret.origin()));
            }
            Held::Stale => {
                writes.push((name.clone(), s.value.clone()));
                said.push(format!(
                    "updated {name} in {file}: its source changed ({})",
                    s.secret.origin()
                ));
            }
            Held::Current => {}
            Held::HandEdited => {
                let have = hash(current.unwrap_or_default());
                if mark.told.as_deref() != Some(have.as_str()) {
                    ui::note(format!(
                        "{name} in {file} was edited by hand, so it is kept; its source, {}, \
                         says something else",
                        s.secret.origin()
                    ));
                    mark.told = Some(have);
                }
                continue;
            }
        }
        *mark = Mark {
            seeded: Some(hash(&s.value)),
            told: None,
        };
    }
    if !writes.is_empty() {
        envfile::upsert(env_path, &writes)?;
        for line in said {
            ui::step(line);
        }
    }
    if record != before {
        let text = serde_json::to_string_pretty(&record)?;
        envfile::write_atomic(&path, &text)
            .with_context(|| format!("recording what was seeded in {}", path.display()))?;
    }
    Ok(())
}

/// What a `sh` or `agent` session gets: every secret the project's tasks
/// get, read from its source now, so a rotated token reaches the next
/// session at once. The first time for a project it asks the same yes as
/// the first seed, whichever verb gets there first. A source that cannot be
/// read is named and left out, and the session still starts.
pub fn for_session(paths: &Paths, project: &str) -> Result<Vec<(String, String)>> {
    let declared = declared(paths, project);
    confirm_first(paths, project, &declared)?;
    let mut out = Vec::new();
    for secret in declared {
        match secret.read(paths, project) {
            Ok(value) => out.push((secret.name, value)),
            Err(err) => ui::note(format!("not in this session: {err:#}")),
        }
    }
    Ok(out)
}

/// The first time a project's secrets are given to one of its tasks, by
/// `up` or a session, each name and its source is printed and the user asked
/// once; after that they are given silently. Records the yes in state.
pub fn confirm_first(paths: &Paths, project: &str, secrets: &[Secret]) -> Result<()> {
    if secrets.is_empty() {
        return Ok(());
    }
    let marker = paths.state.join("seeded").join(project);
    if marker.exists() {
        return Ok(());
    }
    ui::step(format!(
        "first time for {project}; these secrets will be given to its tasks \
         (seeded into their env files, and set in their sh and agent sessions):"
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
                "secrets need a yes the first time; rerun with DEV_YES=1, or in a terminal \
                 ({edit} to change what is given)"
            );
        }
        eprint!("Give them? [Y/n] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        if !matches!(line.trim(), "" | "y" | "Y" | "yes") {
            bail!("not giving them; {edit} and rerun `{BIN} up`, `sh` or `agent`");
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
            config_file: "/nowhere/config.toml".into(),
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

    #[test]
    fn only_what_rickyard_wrote_is_ever_updated() {
        let mark = |v: &str| Mark {
            seeded: Some(hash(v)),
            told: None,
        };
        // nothing there, or a template's empty placeholder
        assert_eq!(judge(None, None, "new"), Held::Absent);
        assert_eq!(judge(Some(""), Some(&mark("old")), "new"), Held::Absent);
        // the source's value, with a record or without (adopted)
        assert_eq!(judge(Some("new"), None, "new"), Held::Current);
        assert_eq!(judge(Some("new"), Some(&mark("old")), "new"), Held::Current);
        // ours, and the source moved on
        assert_eq!(judge(Some("old"), Some(&mark("old")), "new"), Held::Stale);
        // not ours: edited by hand, or there before there was a record
        assert_eq!(
            judge(Some("mine"), Some(&mark("old")), "new"),
            Held::HandEdited
        );
        assert_eq!(judge(Some("old"), None, "new"), Held::HandEdited);
    }

    #[test]
    fn a_stored_value_is_a_secret_and_a_config_line_beside_it_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = paths(&[("CRM", "file:crm")], &[("TRACKER", "file:alpha/tracker")]);
        p.config_dir = dir.path().to_path_buf();
        let write = |rel: &str| {
            let path = dir.path().join("secrets").join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "v\n").unwrap();
        };
        write("_shared/CRM");
        write("_shared/KB");
        write("alpha/KB");
        // a source file for a config line, not named like a variable
        write("alpha/tracker");
        write("beta/BETA_ONLY");
        let got: Vec<String> = declared(&p, "alpha")
            .into_iter()
            .map(|s| format!("{} {}", s.name, s.origin()))
            .collect();
        assert_eq!(
            got,
            vec![
                "CRM file:crm (shared)",
                "KB file:alpha/KB (project)",
                "TRACKER file:alpha/tracker (project)",
            ]
        );
        assert!(valid_name("GH_TOKEN") && valid_name("_X1"));
        assert!(!valid_name("tracker") && !valid_name("1X") && !valid_name("A-B"));
    }
}

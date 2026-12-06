//! `secret set | ls | rm`: a secret without editing config. A value is
//! stored as `<config>/secrets/<project>/<NAME>` (`_shared` for every
//! project's), `0600` in `0700` directories, written whole and renamed into
//! place, and read from there as if config named it (see `secrets`). A
//! value comes from stdin, or a prompt that does not echo; never from an
//! argument, which the host's process list and a shell's history would
//! keep. `ls` says where each secret comes from and how each task holds it,
//! and never prints a value.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;

use crate::cli::{SecretAction, SecretArgs, SecretNameArgs};
use crate::config::Paths;
use crate::layout;
use crate::manifest;
use crate::resolve::{self, Ctx};
use crate::secrets::{self, Held, TaskSeeds};
use crate::ui::{self, BIN};

pub fn run(paths: &Paths, ctx: &Ctx, args: SecretArgs) -> Result<()> {
    match args.action {
        SecretAction::Set(a) => set(paths, ctx, a),
        SecretAction::Rm(a) => rm(paths, ctx, a),
        SecretAction::Ls(a) => ls(paths, ctx, a.project),
    }
}

/// `(project, NAME)`: the project is `None` for the shared layer.
fn target(ctx: &Ctx, args: &SecretNameArgs, verb: &str) -> Result<(Option<String>, String)> {
    let (project, name) = match (args.shared, args.names.as_slice()) {
        (true, [name]) => (None, name.clone()),
        (true, _) => bail!("secret {verb} --shared takes a NAME and no project"),
        (false, [project, name]) => (Some(project.clone()), name.clone()),
        (false, [name]) => match resolve::current_project(ctx) {
            Some(p) => (Some(p.name), name.clone()),
            None => bail!(
                "not in a project: `{BIN} secret {verb} <project> {name}`, or --shared for every project's"
            ),
        },
        (false, _) => bail!("secret {verb} takes [<project>] <NAME>"),
    };
    if let Some(p) = &project {
        layout::validate_slug(p)?;
    }
    if !secrets::valid_name(&name) {
        bail!("{name:?} is not a secret name: capitals, digits and underscores, not starting with a digit");
    }
    Ok((project, name))
}

fn layer_label(project: Option<&str>) -> String {
    match project {
        Some(p) => format!("{p}'s tasks"),
        None => "every project's tasks".to_string(),
    }
}

/// The config line that would win over a stored value of this name.
fn config_line(paths: &Paths, project: Option<&str>, name: &str) -> Option<(String, String)> {
    match project {
        Some(p) => paths
            .project_config(p)
            .secrets
            .get(name)
            .map(|s| (format!("[projects.{p}.secrets]"), s.clone())),
        None => paths
            .user
            .secrets
            .get(name)
            .map(|s| ("[secrets]".to_string(), s.clone())),
    }
}

fn set(paths: &Paths, ctx: &Ctx, args: SecretNameArgs) -> Result<()> {
    let (project, name) = target(ctx, &args, "set")?;
    let value = match crate::term::read_hidden(&format!(
        "{name} for {} (not shown): ",
        layer_label(project.as_deref())
    )) {
        Some(read) => read.context("reading the value")?,
        None => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .context("reading the value from stdin")?;
            text
        }
    };
    // read back as a `file:` source is, trimmed
    let value = value.trim();
    if value.is_empty() {
        bail!("no value given for {name}; nothing stored");
    }
    let dir = secrets::store_dir(paths, project.as_deref());
    private_dir(dir.parent().expect("under the config directory"))?;
    private_dir(&dir)?;
    let path = dir.join(&name);
    crate::envfile::write_atomic(&path, &format!("{value}\n"))
        .with_context(|| format!("storing {}", path.display()))?;
    ui::step(format!(
        "stored {name} for {} in {}",
        layer_label(project.as_deref()),
        path.display()
    ));
    if let Some((table, source)) = config_line(paths, project.as_deref(), &name) {
        ui::note(format!(
            "{table} {name} = {source:?} in your config wins over the stored value; \
             remove that line for this one to be used"
        ));
    } else {
        ui::note("sessions get it from their next `sh` or `agent`, env files on their next `up`");
    }
    Ok(())
}

fn rm(paths: &Paths, ctx: &Ctx, args: SecretNameArgs) -> Result<()> {
    let (project, name) = target(ctx, &args, "rm")?;
    let path = secrets::store_dir(paths, project.as_deref()).join(&name);
    match std::fs::remove_file(&path) {
        Ok(()) => ui::step(format!(
            "removed {name} for {}",
            layer_label(project.as_deref())
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(match config_line(paths, project.as_deref(), &name) {
                Some((table, _)) => anyhow!(
                    "{name} is not stored but written in your config ({table}); remove it there"
                ),
                None => anyhow!(
                    "no stored secret {name} for {}",
                    layer_label(project.as_deref())
                ),
            });
        }
        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
    }
    ui::note("env files keep what was seeded; offshoot never removes a key from one");
    Ok(())
}

/// `0700`, created if missing.
fn private_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if !dir.is_dir() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} private", dir.display()))
}

fn ls(paths: &Paths, ctx: &Ctx, project: Option<String>) -> Result<()> {
    let project = project.or_else(|| resolve::current_project(ctx).map(|p| p.name));
    let Some(project) = project else {
        // no project: what every project's tasks get, and nothing about tasks
        let shared = secrets::shared(paths);
        if shared.is_empty() {
            ui::step("no shared secrets");
        } else {
            let rows = shared
                .iter()
                .map(|s| vec![s.name.clone(), s.layer.word().to_string(), s.source.clone()])
                .collect();
            print_rows(&["NAME", "LAYER", "SOURCE"], rows);
        }
        ui::note(format!(
            "`{BIN} secret ls <project>` adds a project's own, and how its tasks hold them"
        ));
        return Ok(());
    };
    layout::validate_slug(&project)?;
    let declared = secrets::declared(paths, &project);
    if declared.is_empty() {
        ui::step(format!("{project}'s tasks get no secrets"));
        return Ok(());
    }
    let tasks = task_seeds(paths, &project)?;
    // each source read once, to compare; a value is never printed
    let values: Vec<Result<String>> = declared.iter().map(|s| s.read(paths, &project)).collect();
    let mut header = vec!["NAME", "LAYER", "SOURCE"];
    header.extend(tasks.iter().map(|(slug, _)| slug.as_str()));
    let mut stale = false;
    let rows = declared
        .iter()
        .zip(&values)
        .map(|(s, value)| {
            let mut row = vec![s.name.clone(), s.layer.word().to_string(), s.source.clone()];
            for (_, seeds) in &tasks {
                let held = value.as_ref().ok().map(|v| seeds.held(&s.name, v));
                stale |= held == Some(Held::Stale);
                row.push(held.map_or("?", Held::word).to_string());
            }
            row
        })
        .collect();
    print_rows(&header, rows);
    for e in values.iter().filter_map(|v| v.as_ref().err()) {
        ui::note(format!("{e:#}"));
    }
    if stale {
        ui::note(format!(
            "stale: its source changed since it was seeded; the task's next `{BIN} up` updates it"
        ));
    }
    Ok(())
}

/// Each of a project's tasks that has an env file, with what it holds.
pub fn task_seeds(paths: &Paths, project: &str) -> Result<Vec<(String, TaskSeeds)>> {
    let mut out = Vec::new();
    if let Some(p) = layout::project(&paths.root, project) {
        for task in p.tasks()? {
            if let Ok(Some(m)) = manifest::load(&task.dir) {
                let env = m.env_file(&task.dir);
                out.push((
                    task.slug.clone(),
                    TaskSeeds::read(paths, project, &task.slug, &env),
                ));
            }
        }
    }
    Ok(out)
}

fn print_rows(header: &[&str], rows: Vec<Vec<String>>) {
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    let line = |cells: Vec<&str>| {
        let text: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<w$}", w = widths[i]))
            .collect();
        println!("{}", text.join("  ").trim_end());
    };
    line(header.to_vec());
    for row in &rows {
        line(row.iter().map(String::as_str).collect());
    }
}

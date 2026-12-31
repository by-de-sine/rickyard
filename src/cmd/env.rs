//! `env [<project>] [<task>] [--json]`: what of yours enters one task, and
//! from where. Its secrets (name, layer, source, and how its env file holds
//! each), its carry list (name, layer, how each goes in and where), the
//! agents (command, arguments, the names of the variables each sets, mounts)
//! and your compose files for its project. Read-only, and never a value:
//! a source is a path or a variable's name, and a secret is read only to
//! compare it with what the env file holds. `--json` is `format: 1`,
//! additive-only, like `ls`.

use anyhow::Result;
use serde::Serialize;

use crate::cli::EnvArgs;
use crate::config::{Layer, Paths};
use crate::manifest;
use crate::resolve::{self, Ctx, ProjectAlone};
use crate::secrets::{self, Held, TaskSeeds};
use crate::ui::{self, BIN};

#[derive(Serialize)]
struct Document {
    format: u32,
    project: String,
    task: String,
    /// The env file `up` seeds, when the task has a stack.
    env_file: Option<String>,
    secrets: Vec<SecretRow>,
    carry: Vec<CarryRow>,
    /// The default agent. Absent when no agent is configured for the project,
    /// or when there is no telling which is the default, or it does not
    /// resolve (`agent_error` then says why).
    agent: Option<AgentRow>,
    agent_error: Option<String>,
    /// Every agent configured for the project, the default included.
    agents: Vec<NamedRow>,
    compose: Vec<String>,
}

#[derive(Serialize)]
struct SecretRow {
    name: String,
    layer: Layer,
    source: String,
    /// How the env file holds it; absent with no env file, or when the
    /// source cannot be read to compare.
    state: Option<Held>,
    /// Why the source could not be read.
    error: Option<String>,
}

#[derive(Serialize)]
struct CarryRow {
    name: String,
    layer: Layer,
    /// `tool`, `file`, `read-only`, `variable`, or `invalid`.
    kind: String,
    source: String,
    /// Where it lands: a name on `PATH`, a path, or a variable's name.
    dest: Option<String>,
    /// A command run per task whose output is carried instead.
    run: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
struct NamedRow {
    name: String,
    /// What to type to start it: `rickyard <name>`.
    start: String,
    default: bool,
    /// Why it does not resolve; `settings` is then absent.
    error: Option<String>,
    settings: Option<AgentRow>,
}

#[derive(Clone, Serialize)]
struct AgentRow {
    command: String,
    args: Vec<String>,
    /// The names it sets; never their values.
    env: Vec<String>,
    mounts: Vec<String>,
}

pub fn run(paths: &Paths, ctx: &Ctx, args: EnvArgs) -> Result<()> {
    let task = resolve::resolve(ctx, &args.names, "env", ProjectAlone::OneTaskPrompt)?;
    let project = task.project.name.clone();
    // a manifest that cannot be read is not the same as none
    let env_path = manifest::load(&task.dir)?.map(|m| m.env_file(&task.dir));
    let held = env_path
        .as_ref()
        .map(|p| TaskSeeds::read(paths, &project, &task.slug, p));
    let secrets = secrets::declared(paths, &project)
        .into_iter()
        .map(|s| {
            let value = s.read(paths, &project);
            SecretRow {
                state: match (&held, &value) {
                    (Some(h), Ok(v)) => Some(h.held(&s.name, v)),
                    _ => None,
                },
                error: value.err().map(|e| format!("{e:#}")),
                name: s.name,
                layer: s.layer,
                source: s.source,
            }
        })
        .collect();
    let carry = crate::carry::entries(paths, &project)
        .into_iter()
        .map(|l| {
            let described = crate::carry::describe(&l);
            CarryRow {
                kind: described.as_ref().map_or("invalid", |(k, _)| k).to_string(),
                dest: described.as_ref().ok().map(|(_, d)| d.clone()),
                error: described.err().map(|e| format!("{e:#}")),
                name: l.name,
                layer: l.layer,
                source: l.entry.source,
                run: l.entry.run,
            }
        })
        .collect();
    let named = crate::agent::for_project(paths, &project);
    let (default, mut agent_error) = match crate::agent::default_name(paths, &project, &named) {
        Ok(default) => (default, None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let agents: Vec<NamedRow> = named
        .into_iter()
        .map(|n| {
            let (settings, error) = match n.agent {
                Ok(a) => (Some(AgentRow::from(a)), None),
                Err(e) => (None, Some(format!("{e:#}"))),
            };
            NamedRow {
                start: format!("{BIN} {}", crate::cli::agent_word(&n.name)),
                default: default.as_ref() == Some(&n.name),
                name: n.name,
                error,
                settings,
            }
        })
        .collect();
    let picked = agents.iter().find(|a| a.default);
    let agent = picked.and_then(|a| a.settings.clone());
    if let Some(a) = picked {
        agent_error = a.error.clone();
    }
    let doc = Document {
        format: 1,
        project: project.clone(),
        task: task.slug.clone(),
        env_file: env_path.map(|p| p.to_string_lossy().into_owned()),
        secrets,
        carry,
        agent,
        agent_error,
        agents,
        compose: crate::stack::user_compose_files(paths, &project)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    print(&doc, &task.label());
    if let Some(stray) = crate::agent::stray(paths, &project) {
        ui::note(stray);
    }
    Ok(())
}

impl From<crate::agent::Agent> for AgentRow {
    fn from(a: crate::agent::Agent) -> Self {
        AgentRow {
            command: a.command,
            args: a.args,
            env: a.env.into_keys().collect(),
            mounts: a.mounts,
        }
    }
}

fn print(doc: &Document, label: &str) {
    println!("==> what of yours enters {label}");
    println!();
    println!("secrets");
    if doc.secrets.is_empty() {
        println!("    none");
    } else {
        let held = |s: &SecretRow| match (&doc.env_file, s.state, &s.error) {
            (_, _, Some(_)) => "source unreadable".to_string(),
            (None, _, _) => "-".to_string(),
            (_, Some(h), _) => h.word().to_string(),
            _ => "-".to_string(),
        };
        let file = doc
            .env_file
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|n| format!("IN {}", n.to_string_lossy()))
            .unwrap_or_else(|| "IN ENV FILE".to_string());
        ui::table(
            "    ",
            &["NAME", "LAYER", "SOURCE", &file],
            &doc.secrets
                .iter()
                .map(|s| {
                    vec![
                        s.name.clone(),
                        s.layer.word().to_string(),
                        s.source.clone(),
                        held(s),
                    ]
                })
                .collect::<Vec<_>>(),
        );
        for e in doc.secrets.iter().filter_map(|s| s.error.as_ref()) {
            ui::note(e);
        }
    }
    println!();
    println!("carry");
    if doc.carry.is_empty() {
        println!("    none");
    } else {
        ui::table(
            "    ",
            &["NAME", "LAYER", "KIND", "DEST", "SOURCE"],
            &doc.carry
                .iter()
                .map(|c| {
                    let source = match &c.run {
                        Some(run) => format!("{} (through `{run}`)", c.source),
                        None => c.source.clone(),
                    };
                    vec![
                        c.name.clone(),
                        c.layer.word().to_string(),
                        c.kind.clone(),
                        c.dest.clone().unwrap_or_default(),
                        source,
                    ]
                })
                .collect::<Vec<_>>(),
        );
        for e in doc.carry.iter().filter_map(|c| c.error.as_ref()) {
            ui::note(e);
        }
    }
    println!();
    println!("agents");
    if doc.agents.is_empty() {
        println!("    none configured");
    }
    for n in &doc.agents {
        println!(
            "    {}  `{}`{}",
            n.name,
            n.start,
            if n.default {
                format!(", and `{BIN} agent`: the default")
            } else {
                String::new()
            }
        );
        if let Some(e) = &n.error {
            println!("        does not resolve: {e}");
        }
        if let Some(a) = &n.settings {
            let list = |v: &[String]| {
                if v.is_empty() {
                    "-".to_string()
                } else {
                    v.join(" ")
                }
            };
            println!("        command  {}", a.command);
            println!("        args     {}", list(&a.args));
            println!("        env      {}", list(&a.env));
            println!("        mounts   {}", list(&a.mounts));
        }
    }
    // an error that is not one agent's own is about which is the default
    if let (Some(e), false) = (&doc.agent_error, doc.agents.iter().any(|a| a.default)) {
        println!("    default: {e}");
    }
    println!();
    println!("compose (yours, merged last)");
    if doc.compose.is_empty() {
        println!("    none");
    }
    for f in &doc.compose {
        println!("    {f}");
    }
    if doc.secrets.iter().any(|s| s.state == Some(Held::Stale)) {
        println!();
        ui::note(format!(
            "stale: its source changed since it was seeded; `{BIN} up` updates it"
        ));
    }
}

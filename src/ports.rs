//! Host-side port allocation, per task, one slot for every port the manifest
//! declares: slot `k` gives each port `from + k*step`. A port is claimed
//! when a sibling task's env file carries it, or when something really
//! listens on it; a claim of our own is honoured only while the sibling
//! scan still says it is ours. All of it under a lock file per project, so
//! two tasks coming up together cannot pick the same slot.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::path::Path;

use crate::envfile;
use crate::layout::Project;
use crate::manifest::{Manifest, PortSpec};

#[derive(Debug, Clone)]
pub struct Allocation {
    pub slot: usize,
    /// port name -> host port
    pub ports: BTreeMap<String, u16>,
    /// Whether these were already in the task's env file.
    pub reused: bool,
}

/// Every port the manifest declares, for the task at `worktree`.
pub fn allocate(
    state: &Path,
    project: &Project,
    worktree: &Path,
    manifest: &Manifest,
) -> Result<Allocation> {
    if manifest.ports.is_empty() {
        return Ok(Allocation {
            slot: 0,
            ports: BTreeMap::new(),
            reused: false,
        });
    }
    let lock_dir = state.join("ports");
    std::fs::create_dir_all(&lock_dir)?;
    let lock_path = lock_dir.join(format!("{}.lock", project.name));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", lock_path.display()))?;

    let claimed = sibling_claims(project, worktree, manifest)?;
    let ours = envfile::read(&manifest.env_file(worktree));
    if let Some(ports) = our_ports(&ours, &manifest.ports) {
        if ports.values().all(|p| !claimed.contains(p)) {
            let slot = slot_of(&ports, &manifest.ports).unwrap_or(0);
            return Ok(Allocation {
                slot,
                ports,
                reused: true,
            });
        }
    }
    for slot in 0..1000usize {
        let candidate: BTreeMap<String, u16> = manifest
            .ports
            .iter()
            .map(|(name, spec)| port_at(spec, slot).map(|p| (name.clone(), p)))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow!("port range exhausted at slot {slot}"))?;
        let free = candidate
            .values()
            .all(|p| !claimed.contains(p) && listen_free(*p));
        if free {
            return Ok(Allocation {
                slot,
                ports: candidate,
                reused: false,
            });
        }
    }
    bail!("no free port slot for {} after 1000 tries", project.name)
}

fn port_at(spec: &PortSpec, slot: usize) -> Option<u16> {
    let p = spec.from as usize + slot * spec.step as usize;
    (p <= u16::MAX as usize).then_some(p as u16)
}

fn slot_of(ports: &BTreeMap<String, u16>, specs: &BTreeMap<String, PortSpec>) -> Option<usize> {
    let (name, port) = ports.iter().next()?;
    let spec = specs.get(name)?;
    let diff = (*port as usize).checked_sub(spec.from as usize)?;
    Some(diff / spec.step as usize)
}

fn our_ports(
    env: &BTreeMap<String, String>,
    specs: &BTreeMap<String, PortSpec>,
) -> Option<BTreeMap<String, u16>> {
    specs
        .iter()
        .map(|(name, spec)| {
            env.get(&spec.env)
                .and_then(|v| v.parse::<u16>().ok())
                .map(|p| (name.clone(), p))
        })
        .collect()
}

/// Ports held in every sibling worktree's env file (main included).
fn sibling_claims(
    project: &Project,
    worktree: &Path,
    manifest: &Manifest,
) -> Result<BTreeSet<u16>> {
    let mut claimed = BTreeSet::new();
    let mut worktrees: Vec<_> = project.tasks()?.into_iter().map(|t| t.dir).collect();
    worktrees.push(project.main_dir());
    let here = worktree
        .canonicalize()
        .unwrap_or_else(|_| worktree.to_path_buf());
    for dir in worktrees {
        if dir.canonicalize().map(|d| d == here).unwrap_or(false) {
            continue;
        }
        let env = envfile::read(&manifest.env_file(&dir));
        for spec in manifest.ports.values() {
            if let Some(p) = env.get(&spec.env).and_then(|v| v.parse::<u16>().ok()) {
                claimed.insert(p);
            }
        }
    }
    Ok(claimed)
}

/// Bind to test, because `ss` is Linux-only.
pub fn listen_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

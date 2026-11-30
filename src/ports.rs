//! Host-side port allocation, per task, one slot for every port the manifest
//! declares: slot `k` gives each port `from + k*step`. A port is claimed
//! when a sibling task's env file carries it, or when something really
//! listens on it; a claim of our own is honoured only while the sibling
//! scan still says it is ours and it really is a slot (a template's
//! `PORT=3000` is not). All of it under a lock file per project, held until
//! the caller has written the claim into the env file, so two tasks coming
//! up together cannot pick the same slot.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::path::Path;

use crate::envfile;
use crate::layout::Project;
use crate::manifest::{Manifest, PortSpec};

#[derive(Debug)]
pub struct Allocation {
    pub slot: usize,
    /// port name -> host port
    pub ports: BTreeMap<String, u16>,
    /// Whether these were already in the task's env file.
    pub reused: bool,
    /// The project's port lock. A sibling only sees this claim once it is in
    /// the env file, so the caller drops this after writing it, not before.
    pub guard: Option<std::fs::File>,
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
            guard: None,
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
        if let Some(slot) = slot_of(&ports, &manifest.ports) {
            if ports.values().all(|p| !claimed.contains(p)) {
                return Ok(Allocation {
                    slot,
                    ports,
                    reused: true,
                    guard: Some(lock),
                });
            }
        }
    }
    for slot in 0..1000usize {
        let candidate: BTreeMap<String, u16> = manifest
            .ports
            .iter()
            .map(|(name, spec)| port_at(spec, slot).map(|p| (name.clone(), p)))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow!("port range exhausted at slot {slot}"))?;
        // different steps can land two ports of one slot on the same number
        let distinct = candidate.values().collect::<BTreeSet<_>>().len() == candidate.len();
        let free = distinct
            && candidate
                .values()
                .all(|p| !claimed.contains(p) && listen_free(*p));
        if free {
            return Ok(Allocation {
                slot,
                ports: candidate,
                reused: false,
                guard: Some(lock),
            });
        }
    }
    bail!("no free port slot for {} after 1000 tries", project.name)
}

fn port_at(spec: &PortSpec, slot: usize) -> Option<u16> {
    let p = spec.from as usize + slot * spec.step as usize;
    (p <= u16::MAX as usize).then_some(p as u16)
}

/// The one slot every port sits in, or `None` when they are not a slot at
/// all: below `from`, off the step, or in different slots.
fn slot_of(ports: &BTreeMap<String, u16>, specs: &BTreeMap<String, PortSpec>) -> Option<usize> {
    let mut slot = None;
    for (name, port) in ports {
        let spec = specs.get(name)?;
        let diff = (*port as usize).checked_sub(spec.from as usize)?;
        if diff % spec.step as usize != 0 {
            return None;
        }
        let this = diff / spec.step as usize;
        if *slot.get_or_insert(this) != this {
            return None;
        }
    }
    slot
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
        // by its own manifest, whose branch may name another file or other
        // keys, and by ours, for a sibling that has none to read
        let theirs = crate::manifest::load(&dir).ok().flatten();
        for m in std::iter::once(manifest).chain(theirs.as_ref()) {
            let env = envfile::read(&m.env_file(&dir));
            for spec in m.ports.values() {
                if let Some(p) = env.get(&spec.env).and_then(|v| v.parse::<u16>().ok()) {
                    claimed.insert(p);
                }
            }
        }
    }
    Ok(claimed)
}

/// Bind to test, because `ss` is Linux-only. Both addresses, one after the
/// other: std sets `SO_REUSEADDR`, which on BSD and macOS lets a loopback
/// bind succeed beside a wildcard listener, and the other way round.
pub fn listen_free(port: u16) -> bool {
    ["127.0.0.1", "0.0.0.0"]
        .iter()
        .all(|addr| TcpListener::bind((*addr, port)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs() -> BTreeMap<String, PortSpec> {
        let spec = |from| PortSpec {
            from,
            step: 10,
            env: String::new(),
            preview: false,
            container: None,
            service: None,
        };
        [
            ("web".to_string(), spec(42010)),
            ("api".to_string(), spec(42011)),
        ]
        .into()
    }

    fn ports(web: u16, api: u16) -> BTreeMap<String, u16> {
        [("web".to_string(), web), ("api".to_string(), api)].into()
    }

    #[test]
    fn a_listener_on_either_address_claims_the_port() {
        for addr in ["127.0.0.1", "0.0.0.0"] {
            let held = TcpListener::bind((addr, 0)).unwrap();
            let port = held.local_addr().unwrap().port();
            assert!(!listen_free(port), "{addr}:{port} is held");
        }
    }

    #[test]
    fn only_a_real_slot_is_ours_to_keep() {
        assert_eq!(slot_of(&ports(42010, 42011), &specs()), Some(0));
        assert_eq!(slot_of(&ports(42030, 42031), &specs()), Some(2));
        // a template's defaults, a port off the step, ports from two slots
        assert_eq!(slot_of(&ports(3000, 3001), &specs()), None);
        assert_eq!(slot_of(&ports(42015, 42016), &specs()), None);
        assert_eq!(slot_of(&ports(42010, 42021), &specs()), None);
    }
}

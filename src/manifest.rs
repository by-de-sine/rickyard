//! `.dev/stack.toml`, the project manifest, committed with the project so a
//! team shares one description of how its stack comes up. This slice reads
//! only enough to say which driver a project declares; the stack engine
//! arrives with the runtime and compose drivers.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DIR: &str = ".dev";
pub const FILE: &str = "stack.toml";

#[derive(Debug, Deserialize)]
struct Raw {
    stack: Option<RawStack>,
}

#[derive(Debug, Deserialize)]
struct RawStack {
    driver: Option<String>,
}

#[derive(Debug)]
pub struct Manifest {
    /// `compose` (the default) or `script`.
    pub driver: String,
}

/// The project's `.dev/` directory in this worktree, if it has one.
pub fn dev_dir(worktree: &Path) -> Option<PathBuf> {
    let dir = worktree.join(DIR);
    dir.is_dir().then_some(dir)
}

pub fn load(worktree: &Path) -> Result<Option<Manifest>> {
    let path = worktree.join(DIR).join(FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let raw: Raw = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let driver = raw
        .stack
        .and_then(|s| s.driver)
        .unwrap_or_else(|| "compose".to_string());
    Ok(Some(Manifest { driver }))
}

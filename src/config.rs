//! Where things live: the project root, the user config file and the state
//! directory. Each has an environment override (`DEV_SRC`, `DEV_CONFIG`,
//! `DEV_STATE`) because the integration tests build throwaway roots, and
//! because a shared box may want them somewhere unusual.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

use crate::ui::BIN;

#[derive(Debug, Clone)]
pub struct Paths {
    /// `<root>/<project>/` holds every project.
    pub root: PathBuf,
    /// Tool-owned state: trust records now, route records and launch markers later.
    pub state: PathBuf,
}

/// `<config>/config.toml`. Unknown keys are ignored so a newer config keeps
/// working with an older binary.
#[derive(Debug, Default, Deserialize)]
struct UserConfig {
    root: Option<String>,
}

pub fn load() -> Result<Paths> {
    let config_file = match std::env::var_os("DEV_CONFIG") {
        Some(p) => PathBuf::from(p),
        None => dirs::config_dir()
            .unwrap_or_else(|| home().join(".config"))
            .join(BIN)
            .join("config.toml"),
    };
    let user = if config_file.is_file() {
        let text = std::fs::read_to_string(&config_file)
            .with_context(|| format!("reading {}", config_file.display()))?;
        toml::from_str::<UserConfig>(&text)
            .with_context(|| format!("parsing {}", config_file.display()))?
    } else {
        UserConfig::default()
    };
    let root = match std::env::var_os("DEV_SRC") {
        Some(p) => PathBuf::from(p),
        None => match user.root {
            Some(r) => expand_tilde(&r),
            None => home().join("src"),
        },
    };
    let state = match std::env::var_os("DEV_STATE") {
        Some(p) => PathBuf::from(p),
        None => match dirs::state_dir() {
            // Linux: ~/.local/state/offshoot
            Some(d) => d.join(BIN),
            // macOS has no state dir; keep state beside the config, one level down.
            None => dirs::data_local_dir()
                .unwrap_or_else(|| home().join(".local").join("share"))
                .join(BIN)
                .join("state"),
        },
    };
    Ok(Paths { root, state })
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn expand_tilde(s: &str) -> PathBuf {
    match s.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if s == "~" => home(),
        None => PathBuf::from(s),
    }
}

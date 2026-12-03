//! The script driver: the hooks `up` and `down` (which receives
//! `--destroy`) *are* the lifecycle. This is the host-process case, a
//! process under `systemd-run` or the like, which is why it is a hook and
//! not a driver: `systemd-run` has no macOS equivalent. The tool hands the
//! hook `DEV_PORT_<NAME>`, `DEV_HOST`, `DEV_URL`, `DEV_SLUG`, `DEV_PROJECT`
//! and writes the route record itself once `up` exits 0.

use anyhow::Result;

use super::{hooks, Prepared};

pub fn up(p: &Prepared, env: &[(String, String)]) -> Result<()> {
    hooks::run_required(p, "up", &[], env)
}

pub fn down(p: &Prepared, destroy: bool, env: &[(String, String)]) -> Result<()> {
    let args: Vec<String> = if destroy {
        vec!["--destroy".to_string()]
    } else {
        Vec::new()
    };
    hooks::run_required(p, "down", &args, env)
}

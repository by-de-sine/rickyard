//! `sync`: regenerate the router's config from the route records and reload
//! it (or start it). `up` and `down --destroy` do this themselves; `sync` is
//! for after a boot, when the records are there and nothing is serving them,
//! and for after a record was edited or removed by hand.

use anyhow::Result;

use crate::config::Paths;
use crate::{router, routes, ui};

pub fn run(paths: &Paths) -> Result<()> {
    router::publish(paths)?;
    let records = routes::list(&paths.stacks_dir());
    let hosts: usize = records.iter().map(|r| r.entries.len()).sum();
    ui::step(format!(
        "routes published: {hosts} hostname{} from {} stack{}",
        if hosts == 1 { "" } else { "s" },
        records.len(),
        if records.len() == 1 { "" } else { "s" }
    ));
    Ok(())
}

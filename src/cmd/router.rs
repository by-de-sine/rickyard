//! `router serve|stop|status` (hidden): the built-in preview proxy.

use anyhow::Result;

use crate::cli::{RouterAction, RouterArgs};
use crate::config::Paths;
use crate::{router, routes, ui};

pub fn run(paths: &Paths, args: RouterArgs) -> Result<()> {
    match args.action {
        RouterAction::Serve => router::serve(paths),
        RouterAction::Stop => {
            if router::stop(paths)? {
                ui::step("router stopped");
            } else {
                ui::step("no router pid recorded");
            }
            Ok(())
        }
        RouterAction::Status => {
            let r = &paths.user.router;
            let listening = router::is_listening(paths);
            println!(
                "router {} on {}:{} for *.{}",
                if listening {
                    "listening"
                } else {
                    "not listening"
                },
                r.listen,
                r.port,
                paths.zone_owned()
            );
            for rec in routes::list(&paths.stacks_dir()) {
                for (host, port) in &rec.entries {
                    let state = if routes::port_answers(*port) {
                        "up"
                    } else {
                        "down"
                    };
                    println!("  {host} -> :{port} {state}");
                }
            }
            Ok(())
        }
    }
}

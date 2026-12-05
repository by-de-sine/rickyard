mod agent;
mod carry;
mod cli;
mod cmd;
mod config;
mod envfile;
mod forge;
mod git;
mod history;
mod http;
mod launch;
mod layout;
mod lifecycle;
mod manifest;
mod ports;
mod resolve;
mod router;
mod routes;
mod runtime;
mod secrets;
mod shelf;
mod stack;
mod term;
mod trust;
mod ui;

fn main() {
    if let Err(err) = cli::run() {
        ui::error(&err);
        std::process::exit(1);
    }
}

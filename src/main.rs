mod cli;
mod cmd;
mod config;
mod git;
mod layout;
mod manifest;
mod resolve;
mod trust;
mod ui;

fn main() {
    if let Err(err) = cli::run() {
        ui::error(&err);
        std::process::exit(1);
    }
}

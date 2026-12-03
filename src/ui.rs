//! Narration and errors. Steps go to stderr with a `==>` prefix so stdout is
//! left for what a script would capture (a summary, a listing, JSON).

pub const BIN: &str = "offshoot";

pub fn step(msg: impl AsRef<str>) {
    eprintln!("==> {}", msg.as_ref());
}

pub fn note(msg: impl AsRef<str>) {
    eprintln!("    {}", msg.as_ref());
}

pub fn error(err: &anyhow::Error) {
    let mut chain = err.chain();
    if let Some(first) = chain.next() {
        eprintln!("error: {first}");
    }
    for cause in chain {
        eprintln!("  caused by: {cause}");
    }
}

/// `DEV_YES=1` answers every `[Y/n]` prompt, for scripts.
pub fn yes_from_env() -> bool {
    matches!(
        std::env::var("DEV_YES").as_deref(),
        Ok("1") | Ok("true") | Ok("yes")
    )
}

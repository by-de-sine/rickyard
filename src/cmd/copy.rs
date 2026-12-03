//! `copy [file]`: a file (or stdin) to the terminal's clipboard over
//! OSC 52, which works over SSH and from inside a container. Terminals cap
//! the payload, so anything over about 75 KB gets a warning.

use anyhow::{Context, Result};
use std::io::{Read, Write};

use crate::cli::CopyArgs;
use crate::ui;

const WARN_BYTES: usize = 75 * 1024;

pub fn run(args: CopyArgs) -> Result<()> {
    let (bytes, label) = match &args.file {
        Some(path) => (
            std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
            path.display().to_string(),
        ),
        None => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf)?;
            (buf, "stdin".to_string())
        }
    };
    if bytes.len() > WARN_BYTES {
        ui::note(format!(
            "{label} is {} KB; most terminals drop OSC 52 payloads over ~75 KB",
            bytes.len() / 1024
        ));
    }
    let encoded = base64(&bytes);
    let mut seq = format!("\x1b]52;c;{encoded}\x07");
    if std::env::var_os("TMUX").is_some() {
        // DCS passthrough so tmux hands it to the outer terminal
        seq = format!("\x1bPtmux;{}\x1b\\", seq.replace('\x1b', "\x1b\x1b"));
    }
    let mut out: Box<dyn Write> = match std::fs::OpenOptions::new().write(true).open("/dev/tty") {
        Ok(tty) => Box::new(tty),
        Err(_) => Box::new(std::io::stdout()),
    };
    out.write_all(seq.as_bytes())?;
    out.flush()?;
    ui::step(format!(
        "copied {} bytes from {label} to the terminal clipboard",
        bytes.len()
    ));
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }
}

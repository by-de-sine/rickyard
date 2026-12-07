//! The little bit of terminal the watcher needs: width, raw mode for
//! single-key input, and a poll for a key with a timeout. All `libc`,
//! because `stty` and `tput` are not the same everywhere.

use std::io::IsTerminal;

pub fn width() -> usize {
    #[cfg(unix)]
    {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: TIOCGWINSZ fills a winsize; a failure leaves it zeroed.
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    80
}

pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Non-canonical, no echo, no signals from keys, restored on drop.
pub struct RawMode {
    orig: libc::termios,
}

impl RawMode {
    pub fn enter() -> Option<RawMode> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: stdin is a terminal; termios is a plain C struct.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
            return None;
        }
        let mut raw = orig;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return None;
        }
        Some(RawMode { orig })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restoring the attributes we read at entry.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig) };
    }
}

/// One byte from stdin within `timeout_ms`, or `None`.
pub fn poll_key(timeout_ms: i32) -> Option<u8> {
    let mut fds = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd, count 1.
    let n = unsafe { libc::poll(&mut fds, 1, timeout_ms) };
    if n <= 0 || fds.revents & libc::POLLIN == 0 {
        return None;
    }
    let mut byte = [0u8; 1];
    // SAFETY: reading one byte into a one-byte buffer.
    let r = unsafe {
        libc::read(
            libc::STDIN_FILENO,
            byte.as_mut_ptr() as *mut libc::c_void,
            1,
        )
    };
    (r == 1).then_some(byte[0])
}

/// A line typed at the terminal with echo off, after `prompt` on stderr;
/// echo comes back however this returns. `None` when stdin is no terminal.
pub fn read_hidden(prompt: &str) -> Option<std::io::Result<String>> {
    use std::io::{BufRead, Write};
    if !std::io::stdin().is_terminal() {
        return None;
    }
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: stdin is a terminal; termios is a plain C struct.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
        return Some(Err(std::io::Error::last_os_error()));
    }
    struct Restore(libc::termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: restoring the attributes read above.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0) };
        }
    }
    let mut quiet = orig;
    quiet.c_lflag &= !libc::ECHO;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    // SAFETY: as above, with echo off.
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) } != 0 {
        return Some(Err(std::io::Error::last_os_error()));
    }
    let restore = Restore(orig);
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    drop(restore);
    eprintln!();
    Some(read.map(|_| line.trim_end_matches(['\n', '\r']).to_string()))
}

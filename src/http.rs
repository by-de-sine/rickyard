//! Just enough HTTP/1.1 to ask a status code, for readiness and liveness.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// `GET path` at `addr` with `Host: host`; the status code if it answered.
/// `https` says the visitor came over TLS, as a proxy in front would.
pub fn get_status(
    addr: SocketAddr,
    host: &str,
    path: &str,
    https: bool,
    timeout: Duration,
) -> Option<u16> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let proto = if https {
        "X-Forwarded-Proto: https\r\n"
    } else {
        ""
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: rickyard\r\n{proto}Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    // the status line may arrive in pieces
    let deadline = std::time::Instant::now() + timeout;
    let mut head = Vec::new();
    let mut buf = [0u8; 512];
    while !head.contains(&b'\n') && head.len() < 4096 && std::time::Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let line = &head[..head.iter().position(|&b| b == b'\n')?];
    let text = String::from_utf8_lossy(line);
    let mut parts = text.split_whitespace();
    let _version = parts.next()?;
    parts.next()?.parse().ok()
}

/// `http[s]://host[:port]/path` -> `(https, host, port, path)`.
pub fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let (hostport, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, if https { 443 } else { 80 }),
    };
    Some((https, host.to_string(), port, path))
}

#[cfg(test)]
mod tests {
    use super::split_url;

    #[test]
    fn a_query_is_not_part_of_the_port() {
        let (https, host, port, path) = split_url("http://127.0.0.1:8080?ready=1").unwrap();
        assert!(!https);
        assert_eq!(
            (host.as_str(), port, path.as_str()),
            ("127.0.0.1", 8080, "/?ready=1")
        );
    }
}

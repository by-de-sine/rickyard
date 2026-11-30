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
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: offshoot\r\n{proto}Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).ok()?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut parts = head.split_whitespace();
    let _version = parts.next()?;
    parts.next()?.parse().ok()
}

/// `http[s]://host[:port]/path` -> `(https, host, port, path)`.
pub fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, if https { 443 } else { 80 }),
    };
    Some((https, host.to_string(), port, path.to_string()))
}

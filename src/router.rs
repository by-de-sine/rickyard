//! Preview hostnames. The built-in driver is a small reverse proxy on
//! `*.<zone>` (`localhost` by default: every modern resolver and browser
//! sends `*.localhost` to loopback with no DNS). It re-reads the route
//! records per request, so publishing is writing a file. A dead hostname
//! answers a 503 that names the fixing command; the bare zone answers an
//! index of what is up. Flat naming, `<project>-<slug>`, never nested.

use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::Paths;
use crate::routes;
use crate::ui::{self, BIN};

/// `<project>-<slug><suffix>.<zone>`
pub fn host(zone: &str, project: &str, slug: &str, suffix: &str) -> String {
    format!("{project}-{slug}{suffix}.{zone}")
}

pub fn url(paths: &Paths, host: &str) -> String {
    match paths.user.router.driver.as_str() {
        "caddy" => format!("http://{host}"),
        _ => {
            let port = paths.user.router.port;
            if port == 80 {
                format!("http://{host}")
            } else {
                format!("http://{host}:{port}")
            }
        }
    }
}

fn listen_addr(paths: &Paths) -> Result<SocketAddr> {
    let r = &paths.user.router;
    format!("{}:{}", r.listen, r.port)
        .parse()
        .with_context(|| format!("router listen {}:{}", r.listen, r.port))
}

pub fn is_listening(paths: &Paths) -> bool {
    listen_addr(paths)
        .map(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok())
        .unwrap_or(false)
}

fn pid_file(paths: &Paths) -> std::path::PathBuf {
    paths.state.join("router.pid")
}

/// Start the proxy in its own session if nothing answers on its port.
pub fn ensure_running(paths: &Paths) -> Result<()> {
    if paths.user.router.driver != "builtin" {
        return Ok(());
    }
    if is_listening(paths) {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(&paths.state)?;
    let log = std::fs::File::create(paths.state.join("router.log"))?;
    let err = log.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.args(["router", "serve"])
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    // SAFETY: setsid in the child only.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd.spawn().context("starting the router")?;
    std::fs::write(pid_file(paths), child.id().to_string())?;
    let started = Instant::now();
    while !is_listening(paths) {
        if started.elapsed() > Duration::from_secs(5) {
            bail!(
                "the router did not start on {}:{}; see {}",
                paths.user.router.listen,
                paths.user.router.port,
                paths.state.join("router.log").display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    ui::step(format!(
        "router listening on {}:{} for *.{}",
        paths.user.router.listen,
        paths.user.router.port,
        paths.zone_owned()
    ));
    Ok(())
}

pub fn stop(paths: &Paths) -> Result<bool> {
    let Ok(text) = std::fs::read_to_string(pid_file(paths)) else {
        return Ok(false);
    };
    let Ok(pid) = text.trim().parse::<i32>() else {
        return Ok(false);
    };
    // SAFETY: TERM to the pid we wrote.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    let _ = std::fs::remove_file(pid_file(paths));
    Ok(rc == 0)
}

/// Blocking: the proxy itself (`offshoot router serve`).
pub fn serve(paths: &Paths) -> Result<()> {
    let addr = listen_addr(paths)?;
    let listener = TcpListener::bind(addr).with_context(|| format!("binding {addr}"))?;
    let stacks = paths.stacks_dir();
    let zone = paths.zone_owned();
    let port = paths.user.router.port;
    eprintln!(
        "==> router on {addr} for *.{zone}, routes in {}",
        stacks.display()
    );
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let stacks = stacks.clone();
        let zone = zone.clone();
        std::thread::spawn(move || {
            let _ = handle(stream, &stacks, &zone, port);
        });
    }
    Ok(())
}

fn handle(mut client: TcpStream, stacks: &Path, zone: &str, port: u16) -> std::io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = client.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 65536 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let host = text
        .lines()
        .skip(1)
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("host").then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    let bare_host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    let records = routes::list(stacks);
    if bare_host.is_empty()
        || bare_host == zone
        || bare_host == "localhost"
        || bare_host.parse::<std::net::IpAddr>().is_ok()
    {
        return respond(&mut client, 200, &index_page(&records, zone, port));
    }
    match routes::find_host(&records, &bare_host) {
        None => respond(&mut client, 404, &not_found_page(&bare_host, zone, port)),
        Some((record, upstream_port)) => {
            let upstream: SocketAddr = ([127, 0, 0, 1], upstream_port).into();
            match TcpStream::connect_timeout(&upstream, Duration::from_secs(2)) {
                Err(_) => respond(&mut client, 503, &down_page(record, upstream_port)),
                Ok(mut upstream) => {
                    client.set_read_timeout(None)?;
                    upstream.write_all(&head)?;
                    pump(client, upstream)
                }
            }
        }
    }
}

/// Bytes both ways until either side closes; upgrades and keep-alive ride along.
fn pump(client: TcpStream, upstream: TcpStream) -> std::io::Result<()> {
    let mut c2u_in = client.try_clone()?;
    let mut c2u_out = upstream.try_clone()?;
    let mut u2c_in = upstream;
    let mut u2c_out = client;
    let t = std::thread::spawn(move || {
        let _ = std::io::copy(&mut u2c_in, &mut u2c_out);
        let _ = u2c_out.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut c2u_in, &mut c2u_out);
    let _ = c2u_out.shutdown(Shutdown::Write);
    let _ = t.join();
    Ok(())
}

fn respond(client: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(head.as_bytes())?;
    client.write_all(body.as_bytes())?;
    client.shutdown(Shutdown::Both)
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font:15px/1.5 system-ui,sans-serif;max-width:48em;margin:3em auto;padding:0 1em;color:#222}}\
         code{{background:#f2f2f2;padding:.1em .3em;border-radius:3px}}li{{margin:.3em 0}}.down{{color:#a33}}.up{{color:#282}}</style>\
         </head><body>{body}</body></html>"
    )
}

fn index_page(records: &[routes::Record], zone: &str, port: u16) -> String {
    let mut items = String::new();
    for r in records {
        for (i, (host, upstream)) in r.entries.iter().enumerate() {
            let up = routes::port_answers(*upstream);
            let state = if up {
                "<span class=up>up</span>"
            } else {
                "<span class=down>down</span>"
            };
            let url = if port == 80 {
                format!("http://{host}")
            } else {
                format!("http://{host}:{port}")
            };
            let label = if i == 0 {
                format!("{}/{}", r.project, r.slug)
            } else {
                host.clone()
            };
            items.push_str(&format!(
                "<li><a href=\"{url}\">{label}</a> &rarr; :{upstream} {state}</li>"
            ));
        }
    }
    if items.is_empty() {
        items.push_str(&format!("<li>nothing published yet; <code>{BIN} up &lt;project&gt; &lt;task&gt;</code> publishes a preview</li>"));
    }
    page(
        &format!("{BIN} previews"),
        &format!("<h1>Previews on *.{zone}</h1><ul>{items}</ul>"),
    )
}

fn not_found_page(host: &str, zone: &str, port: u16) -> String {
    let index = if port == 80 {
        format!("http://{zone}/")
    } else {
        format!("http://{zone}:{port}/")
    };
    page(
        "no such preview",
        &format!("<h1>No preview at <code>{host}</code></h1><p>Nothing has published that hostname. See the <a href=\"{index}\">index</a>.</p>"),
    )
}

fn down_page(record: &routes::Record, port: u16) -> String {
    page(
        "preview down",
        &format!(
            "<h1>{}/{} is down</h1><p>The route exists but nothing answers on port {port}.</p>\
             <p>Bring it back with <code>{BIN} up {} {}</code>.</p>",
            record.project, record.slug, record.project, record.slug
        ),
    )
}

// ---- the Caddy driver -------------------------------------------------------
//
// For a shared box with a real zone: regenerate a Caddyfile from the route
// records and reload. Only task vhosts; a dead one answers a 503 that names
// the fixing command; the bare zone answers an index. Whatever else the box
// serves through Caddy lives in its own config, imported or not; that is
// the box's business, not the tool's.

/// Called after every route change. The built-in driver reads records
/// live, so it has nothing to do.
pub fn publish(paths: &Paths) -> Result<()> {
    if paths.user.router.driver != "caddy" {
        return Ok(());
    }
    let records = routes::list(&paths.stacks_dir());
    let zone = paths.zone_owned();
    let text = caddyfile(&records, &zone);
    let file = crate::config::expand_tilde(
        paths
            .user
            .router
            .caddyfile
            .as_deref()
            .unwrap_or("~/.config/offshoot/Caddyfile"),
    );
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
    let status = Command::new("caddy")
        .args(["reload", "--adapter", "caddyfile", "--config"])
        .arg(&file)
        .arg("--address")
        .arg(&paths.user.router.admin)
        .stdin(Stdio::null())
        .status()
        .context("running caddy reload (is caddy on PATH?)")?;
    if !status.success() {
        bail!("caddy reload failed for {}", file.display());
    }
    ui::step(format!("caddy reloaded from {}", file.display()));
    Ok(())
}

fn caddyfile(records: &[routes::Record], zone: &str) -> String {
    let mut out = String::from("# generated by offshoot from its route records; do not edit\n\n");
    out.push_str(&format!(
        "{zone} {{\n\trespond \"{}\" 200\n}}\n\n",
        index_text(records, zone).replace('"', "'")
    ));
    for r in records {
        for (host, port) in &r.entries {
            out.push_str(&format!(
                "{host} {{\n\treverse_proxy 127.0.0.1:{port} {{\n\t\t@down status 502 503\n\t\thandle_response @down {{\n\t\t\trespond \"{p}/{s} is down; bring it back with `{BIN} up {p} {s}`\" 503\n\t\t}}\n\t}}\n}}\n\n",
                p = r.project,
                s = r.slug
            ));
        }
    }
    out.push_str(&format!(
        "*.{zone} {{\n\trespond \"no such preview; `{BIN} up <project> <task>` publishes one\" 404\n}}\n"
    ));
    out
}

fn index_text(records: &[routes::Record], zone: &str) -> String {
    let mut lines = vec![format!("previews on *.{zone}")];
    for r in records {
        if let Some((host, port)) = r.preview() {
            lines.push(format!("{}/{}  http://{host}  :{port}", r.project, r.slug));
        }
    }
    lines.join("\\n")
}

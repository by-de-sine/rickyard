//! Route records: `<state>/stacks/<project>--<slug>`, one `host port` per
//! line, the first line the preview hostname. The router reads them, `url`
//! reads them, `ls` reads them. "Up" means something answers on the port,
//! the one definition true for a container and a host process alike.

use anyhow::{Context, Result};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub project: String,
    pub slug: String,
    /// `(host, port)`, preview first.
    pub entries: Vec<(String, u16)>,
}

impl Record {
    pub fn preview(&self) -> Option<&(String, u16)> {
        self.entries.first()
    }

    pub fn file_name(&self) -> String {
        format!("{}--{}", self.project, self.slug)
    }
}

pub fn path(stacks: &Path, project: &str, slug: &str) -> PathBuf {
    stacks.join(format!("{project}--{slug}"))
}

pub fn write(stacks: &Path, record: &Record) -> Result<PathBuf> {
    std::fs::create_dir_all(stacks).with_context(|| format!("creating {}", stacks.display()))?;
    let path = stacks.join(record.file_name());
    let text: String = record
        .entries
        .iter()
        .map(|(h, p)| format!("{h} {p}\n"))
        .collect();
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub fn read(stacks: &Path, project: &str, slug: &str) -> Option<Record> {
    parse(&path(stacks, project, slug), project, slug)
}

fn parse(path: &Path, project: &str, slug: &str) -> Option<Record> {
    let text = std::fs::read_to_string(path).ok()?;
    let entries: Vec<(String, u16)> = text
        .lines()
        .filter_map(|l| {
            let (h, p) = l.trim().split_once(' ')?;
            Some((h.to_string(), p.trim().parse().ok()?))
        })
        .collect();
    (!entries.is_empty()).then(|| Record {
        project: project.to_string(),
        slug: slug.to_string(),
        entries,
    })
}

pub fn remove(stacks: &Path, project: &str, slug: &str) -> Result<bool> {
    let p = path(stacks, project, slug);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", p.display())),
    }
}

/// Every record, sorted by file name.
pub fn list(stacks: &Path) -> Vec<Record> {
    let Ok(entries) = std::fs::read_dir(stacks) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| {
            let (project, slug) = name.split_once("--")?;
            parse(&stacks.join(name), project, slug)
        })
        .collect()
}

/// Does anything answer on `127.0.0.1:<port>`?
pub fn port_answers(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

/// The record whose preview or extra host is `host` (port stripped).
pub fn find_host<'a>(records: &'a [Record], host: &str) -> Option<(&'a Record, u16)> {
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    records.iter().find_map(|r| {
        r.entries
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(&host))
            .map(|(_, p)| (r, *p))
    })
}

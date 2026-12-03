//! `KEY=VALUE` env files. `upsert` rewrites only the keys the tool owns,
//! through a temp file beside the target, `0600`, atomic rename; everything
//! else in the file, comments and order included, is left as it was.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

pub fn read(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in text.lines() {
        if let Some((k, v)) = parse_line(line) {
            out.insert(k.to_string(), v);
        }
    }
    out
}

fn parse_line(line: &str) -> Option<(&str, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed);
    let (k, v) = trimmed.split_once('=')?;
    let k = k.trim();
    if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((k, unquote(v.trim())))
}

/// Write `entries` into `path`. With `only_absent`, a key that already has a
/// value keeps it (seed once, never overwrite); a key present but empty, the
/// placeholder a template ships, counts as absent. Returns the keys written.
/// A file that exists but cannot be read is an error, never a rewrite.
pub fn upsert(path: &Path, entries: &[(String, String)], only_absent: bool) -> Result<Vec<String>> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "reading {} (left as it is rather than rewritten blind)",
                    path.display()
                )
            })
        }
    };
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let mut written = Vec::new();
    for (key, value) in entries {
        let at: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| parse_line(l).is_some_and(|(k, _)| k == key))
            .map(|(i, _)| i)
            .collect();
        // the last assignment is the one that counts
        let current = at.last().and_then(|&i| parse_line(&lines[i])).map(|p| p.1);
        match current {
            Some(old) if only_absent && !old.is_empty() => {}
            Some(old) if &old == value && at.len() == 1 => {}
            Some(_) => {
                lines[at[0]] = format!("{key}={}", quote(value));
                for &i in at[1..].iter().rev() {
                    lines.remove(i);
                }
                written.push(key.clone());
            }
            None => {
                lines.push(format!("{key}={}", quote(value)));
                written.push(key.clone());
            }
        }
    }
    if written.is_empty() && path.exists() {
        return Ok(written);
    }
    let mut text = lines.join("\n");
    text.push('\n');
    write_atomic(path, &text)?;
    Ok(written)
}

/// One line, whatever the value holds, in the dialect compose, dotenv and a
/// shell all read the same way: bare when it is plain, single quotes
/// (literal: no `$` interpolation, no escapes) when it is not, and double
/// quotes with escapes only for what single quotes cannot carry.
fn quote(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        return value.to_string();
    }
    if !value.contains(['\'', '\n', '\r']) {
        return format!("'{value}'");
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '`' => out.push_str("\\`"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].to_string();
    }
    if !(v.len() >= 2 && v.starts_with('"') && v.ends_with('"')) {
        return v.to_string();
    }
    let mut out = String::with_capacity(v.len());
    let mut chars = v[1..v.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(c @ ('\\' | '"' | '$' | '`')) => out.push(c),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Temp file beside the target, `0600`, atomic rename.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "env".to_string());
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
        .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_assignment_of_an_owned_key_agrees_and_backticks_stay_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "PORT=1\nKEEP=k\nPORT=2\n").unwrap();
        upsert(&path, &[("PORT".into(), "3".into())], false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "PORT=3\nKEEP=k\n");
        let awkward = "it's `id`";
        assert_eq!(quote(awkward), "\"it's \\`id\\`\"");
        assert_eq!(unquote(&quote(awkward)), awkward);
    }

    #[test]
    fn upsert_rewrites_only_owned_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "# keep me\nA=1\nB=two words\nC=3\n").unwrap();
        let written = upsert(
            &path,
            &[("B".into(), "changed".into()), ("D".into(), "new".into())],
            false,
        )
        .unwrap();
        assert_eq!(written, vec!["B", "D"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "# keep me\nA=1\nB=changed\nC=3\nD=new\n");
        let written = upsert(&path, &[("A".into(), "9".into())], true).unwrap();
        assert!(written.is_empty());
        assert_eq!(read(&path)["A"], "1");
        assert_eq!(read(&path)["B"], "changed");
    }

    #[test]
    fn values_with_spaces_are_quoted_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        upsert(&path, &[("X".into(), "a b".into())], false).unwrap();
        assert_eq!(read(&path)["X"], "a b");
    }

    #[test]
    fn any_value_stays_on_one_line_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let values = [
            "plain-1.2:3/4",
            "",
            "pa$$word # not a comment",
            "it's",
            "-----BEGIN KEY-----\nabc\ndef\n-----END KEY-----",
            "back\\slash \"quoted\" and 'single'\r\n",
        ];
        let entries: Vec<(String, String)> = values
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("K{i}"), v.to_string()))
            .collect();
        upsert(&path, &entries, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), values.len(), "{text}");
        // nothing compose would interpolate: `$` only inside single quotes or escaped
        assert!(text.contains("K2='pa$$word # not a comment'"), "{text}");
        let back = read(&path);
        for (k, v) in &entries {
            assert_eq!(&back[k], v, "{text}");
        }
        // unchanged values are not rewritten
        assert!(upsert(&path, &entries, false).unwrap().is_empty());
    }

    #[test]
    fn an_empty_placeholder_counts_as_absent_when_seeding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "TOKEN=\nSET=mine\n").unwrap();
        let written = upsert(
            &path,
            &[
                ("TOKEN".into(), "t".into()),
                ("SET".into(), "theirs".into()),
            ],
            true,
        )
        .unwrap();
        assert_eq!(written, vec!["TOKEN"]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "TOKEN=t\nSET=mine\n"
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, b"KEEP=1\n\xff\xfe\n").unwrap();
        assert!(upsert(&path, &[("A".into(), "1".into())], false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"KEEP=1\n\xff\xfe\n");
    }
}

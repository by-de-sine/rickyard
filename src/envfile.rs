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
            out.insert(k.to_string(), v.to_string());
        }
    }
    out
}

fn parse_line(line: &str) -> Option<(&str, &str)> {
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
    let v = v.trim();
    let v = v
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(v);
    Some((k, v))
}

/// Write `entries` into `path`. With `only_absent`, a key already present
/// keeps its value (seed once, never overwrite). Returns the keys written.
pub fn upsert(path: &Path, entries: &[(String, String)], only_absent: bool) -> Result<Vec<String>> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let mut written = Vec::new();
    for (key, value) in entries {
        let pos = lines
            .iter()
            .position(|l| parse_line(l).map(|(k, _)| k == key).unwrap_or(false));
        match pos {
            Some(i) if only_absent => {
                let _ = i;
            }
            Some(i) => {
                lines[i] = format!("{key}={}", quote(value));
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

fn quote(value: &str) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c == '#' || c == '"' || c == '\'')
    {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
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
}

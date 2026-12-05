//! `share <file.html> [name] [--dir DIR]`: one self-contained HTML file
//! from a page and what it loads, written to `[share] dir` (`~/share`).
//!
//! Local stylesheets and scripts are inlined, local images become data
//! URIs, and Google Fonts are downloaded, cut down to the characters the
//! page uses, and embedded. The result makes no network request, so it
//! opens from a chat upload, an attachment or a USB stick.
//!
//! Cutting fonts down needs fonttools' `pyftsubset` (on `PATH`, or fetched
//! by `uvx` when that is installed); without either the whole latin face is
//! embedded and the file is only larger. Whatever is still loaded from
//! elsewhere is listed, and the exit status is 1: the file was written, but
//! it is not self-contained.
//!
//! This reads HTML and CSS well enough to bundle a page someone wrote, not
//! as a browser does. Known limits: a `<base href>` is not applied; an
//! image's `srcset` candidates are dropped in favour of its inlined `src`;
//! a module script that imports other files is left as a file (and so
//! reported); CSS is searched as text with comments removed, so a `url`
//! spelled with escapes is not seen.

use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cli::ShareArgs;
use crate::config::{expand_tilde, Paths};
use crate::runtime::on_path;

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36";

pub fn run(paths: &Paths, args: ShareArgs) -> Result<()> {
    let src = args
        .file
        .canonicalize()
        .with_context(|| format!("no such file: {}", args.file.display()))?;
    if !src.is_file() {
        bail!("{} is not a file", src.display());
    }
    let dir = match (&args.dir, &paths.user.share.dir) {
        (Some(d), _) => d.clone(),
        (None, Some(d)) => expand_tilde(d),
        (None, None) => expand_tilde("~/share"),
    };
    let name = match &args.name {
        Some(n) if n.contains('/') || n.starts_with('.') => {
            bail!("{n:?} is not a file name; --dir says where it goes")
        }
        Some(n) => n.clone(),
        None => src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "page.html".to_string()),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let out = dir.join(&name);
    // the bundle is written over whatever is at `out`; the page itself, by
    // any name that reaches it, is the one file that must not be
    let same_file = |a: &Path, b: &Path| {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    };
    // a symlink resolves to the page; a hard link is the page under another name
    if out.canonicalize().is_ok_and(|o| o == src) || same_file(&out, &src) {
        bail!(
            "{} is the page itself; give the bundle another name or --dir",
            out.display()
        );
    }

    let html =
        std::fs::read_to_string(&src).with_context(|| format!("reading {}", src.display()))?;
    let base = src.parent().unwrap_or(Path::new("."));
    let html = inline_local(&html, base);
    let (html, fonts) = inline_google_fonts(html, &fetch);
    let title = src
        .file_stem()
        .map(|s| s.to_string_lossy().replace('-', " "))
        .unwrap_or_default();
    let html = ensure_document(html, &title);
    std::fs::write(&out, &html).with_context(|| format!("writing {}", out.display()))?;

    let (remote, dangling) = leftovers(&html);
    println!("  {}", out.display());
    let size = html.len() / 1024;
    match fonts {
        Some((before, after)) => println!(
            "  {size} KB  ·  fonts {} → {} KB",
            before / 1024,
            after / 1024
        ),
        None => println!("  {size} KB"),
    }
    println!("  network requests: {}", remote.len());
    for url in &remote {
        println!("    {url}");
    }
    if !dangling.is_empty() {
        println!("  local files not inlined: {}", dangling.len());
        for path in &dangling {
            println!("    {path}");
        }
    }
    if !remote.is_empty() || !dangling.is_empty() {
        bail!("the bundle still loads from elsewhere; it was written, but is not self-contained");
    }
    Ok(())
}

/// One HTML tag, as far as bundling needs it.
struct Tag {
    /// Byte range of the whole tag in the source, `<` to `>` inclusive.
    start: usize,
    end: usize,
    name: String,
    attrs: Vec<(String, String)>,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Elements whose body is text, never markup.
const TEXT_BODIES: [&str; 4] = ["script", "style", "textarea", "title"];

/// Every opening tag, in order. Comments, and the bodies of `<script>`,
/// `<style>`, `<textarea>` and `<title>`, are skipped: a `<` in there is
/// not markup.
fn tags(html: &str) -> Vec<Tag> {
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = html[i..].find('<') {
        let start = i + off;
        if html[start..].starts_with("<!--") {
            i = html[start..]
                .find("-->")
                .map(|e| start + e + 3)
                .unwrap_or(html.len());
            continue;
        }
        let mut j = start + 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        if j == start + 1 {
            i = start + 1;
            continue;
        }
        let name = lower[start + 1..j].to_string();
        let mut attrs = Vec::new();
        let mut closed = None;
        while j < bytes.len() {
            while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'/') {
                j += 1;
            }
            if j >= bytes.len() {
                break;
            }
            if bytes[j] == b'>' {
                closed = Some(j + 1);
                break;
            }
            let key_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            let key = lower[key_start..j].to_string();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value = String::new();
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let v_start = j + 1;
                    j = v_start;
                    while j < bytes.len() && bytes[j] != quote {
                        j += 1;
                    }
                    value = html[v_start..j.min(bytes.len())].to_string();
                    j = (j + 1).min(bytes.len());
                } else {
                    let v_start = j;
                    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                        j += 1;
                    }
                    value = html[v_start..j].to_string();
                }
            }
            if key.is_empty() {
                // nothing a tag can hold; step past it so the scan moves on
                j += 1;
                continue;
            }
            // `a&amp;b.png` names the file `a&b.png`
            let value = decode_references(&value).unwrap_or(value);
            attrs.push((key, value));
        }
        let Some(end) = closed else {
            break;
        };
        i = end;
        if TEXT_BODIES.contains(&name.as_str()) {
            if let Some(e) = end_tag(&lower, end, &name) {
                i = e;
            }
        }
        out.push(Tag {
            start,
            end,
            name,
            attrs,
        });
    }
    out
}

/// Where `</name` begins at or after `from`, as an end tag and not the
/// start of a longer name: `</textarea-note>` does not close a textarea.
/// `lower` is the page in lower case.
fn end_tag(lower: &str, from: usize, name: &str) -> Option<usize> {
    let close = format!("</{name}");
    let mut at = from;
    while let Some(e) = lower[at..].find(&close) {
        let start = at + e;
        let after = lower.as_bytes().get(start + close.len());
        if !after.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return Some(start);
        }
        at = start + close.len();
    }
    None
}

fn is_remote(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.starts_with("http:") || u.starts_with("https:") || u.starts_with("//")
}

/// A reference that names nothing to fetch.
fn is_inert(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.is_empty()
        || u.starts_with('#')
        || u.starts_with("data:")
        || u.starts_with("mailto:")
        || u.starts_with("tel:")
        || u.starts_with("javascript:")
        || u.starts_with("about:")
}

/// `rel` against `base`, refusing anything that escapes it: a page must not
/// be able to pull in a file from elsewhere on the machine.
fn under_base(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.split(['?', '#']).next().unwrap_or(rel);
    let rel = percent_decode(rel.trim());
    let base = base.canonicalize().ok()?;
    let path = base.join(rel).canonicalize().ok()?;
    (path.is_file() && path.starts_with(&base)).then_some(path)
}

/// A URL path as the file name it stands for: `my%20photo.png` is
/// `my photo.png`. A `%` that is not an escape is itself.
fn percent_decode(path: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let bytes = path.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::ffi::OsString::from_vec(out)
}

/// An attribute as it was, for a tag that is written out again.
fn attr_text(k: &str, v: &str) -> String {
    if v.is_empty() {
        format!(" {k}")
    } else {
        format!(
            " {k}=\"{}\"",
            v.replace('&', "&amp;").replace('"', "&quot;")
        )
    }
}

fn mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Local stylesheets, scripts and images, folded into the page.
fn inline_local(html: &str, base: &Path) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    for tag in tags(html) {
        if tag.start < at {
            continue;
        }
        let replacement: Option<(usize, String)> = match tag.name.as_str() {
            "link" => {
                let stylesheet = tag.attr("rel").is_some_and(|r| {
                    r.to_ascii_lowercase()
                        .split_whitespace()
                        .any(|w| w == "stylesheet")
                });
                tag.attr("href")
                    .filter(|h| stylesheet && !is_remote(h))
                    .and_then(|h| under_base(base, h))
                    .and_then(|p| Some((css_dir(base, &p), std::fs::read_to_string(p).ok()?)))
                    .map(|(dir, css)| {
                        // what the stylesheet names is beside the
                        // stylesheet, not beside the page it now sits in
                        let css = rebase_css(&css, &dir);
                        // only under the condition the link had
                        let media = tag
                            .attr("media")
                            .filter(|m| !m.trim().is_empty())
                            .map(|m| attr_text("media", m))
                            .unwrap_or_default();
                        (
                            tag.end,
                            format!("<style{media}>\n{}\n</style>", css_in_style(&css)),
                        )
                    })
            }
            "script" => tag
                .attr("src")
                .filter(|s| !is_remote(s))
                .and_then(|s| under_base(base, s))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|js| {
                    let close = end_tag(&lower, tag.end, "script")?;
                    let end = close + html[close..].find('>')? + 1;
                    // a module that imports other files finds them from its
                    // own URL, which a data URL does not have: it stays a
                    // file, and is reported as one the bundle does not carry
                    let module = tag.attr("type").is_some_and(|t| t.trim() == "module");
                    if module && js.contains("import") {
                        return None;
                    }
                    // `defer`, `async` and modules run when an external
                    // script would, and an inline one does not; and an
                    // inlined `</script>` would end the element early. Those
                    // keep their tag and carry the source as a data URL.
                    let scheduled = tag.attrs.iter().any(|(k, v)| {
                        k == "defer"
                            || k == "async"
                            || k == "nomodule"
                            || (k == "type" && v.trim() == "module")
                    });
                    if scheduled || js.to_ascii_lowercase().contains("</script") {
                        let mut rebuilt = String::from("<script");
                        for (k, v) in &tag.attrs {
                            if k == "src" {
                                rebuilt.push_str(&format!(
                                    " src=\"data:text/javascript;base64,{}\"",
                                    base64(js.as_bytes())
                                ));
                            } else if k != "integrity" {
                                rebuilt.push_str(&attr_text(k, v));
                            }
                        }
                        rebuilt.push_str("></script>");
                        return Some((end, rebuilt));
                    }
                    let kind = tag
                        .attr("type")
                        .map(|t| attr_text("type", t))
                        .unwrap_or_default();
                    Some((end, format!("<script{kind}>\n{js}\n</script>")))
                }),
            "img" => tag
                .attr("src")
                .filter(|s| !is_remote(s) && !is_inert(s))
                .and_then(|s| under_base(base, s))
                .and_then(|p| Some((mime(&p)?, std::fs::read(&p).ok()?)))
                .map(|(mime, bytes)| {
                    let mut rebuilt = String::from("<img");
                    for (k, v) in &tag.attrs {
                        if k == "src" {
                            rebuilt.push_str(&format!(
                                " src=\"data:{mime};base64,{}\"",
                                base64(&bytes)
                            ));
                        } else if k == "srcset" {
                            // the candidates are files this bundle does not carry
                        } else {
                            rebuilt.push_str(&attr_text(k, v));
                        }
                    }
                    rebuilt.push('>');
                    (tag.end, rebuilt)
                }),
            _ => None,
        };
        if let Some((end, text)) = replacement {
            out.push_str(&html[at..tag.start]);
            out.push_str(&text);
            at = end;
        }
    }
    out.push_str(&html[at..]);
    out
}

/// The stylesheet's directory, relative to the page's: `css/` for
/// `css/site.css`, empty for one beside the page.
fn css_dir(base: &Path, sheet: &Path) -> String {
    let rel = base
        .canonicalize()
        .ok()
        .and_then(|b| sheet.parent()?.strip_prefix(b).ok().map(Path::to_path_buf))
        .unwrap_or_default();
    match rel.to_string_lossy().as_ref() {
        "" => String::new(),
        dir => format!("{dir}/"),
    }
}

/// CSS with its comments blanked out, the same length, so a position in
/// one is a position in the other.
fn without_comments(css: &str) -> String {
    let mut out = css.to_string().into_bytes();
    let mut at = 0;
    while let Some(i) = css[at..].find("/*") {
        let start = at + i;
        let end = css[start + 2..]
            .find("*/")
            .map(|e| start + 2 + e + 2)
            .unwrap_or(css.len());
        for b in &mut out[start..end] {
            if !b.is_ascii_whitespace() {
                *b = b' ';
            }
        }
        at = end;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The byte ranges of what a stylesheet loads: the inside of each `url(…)`
/// and of each quoted `@import`, quotes excluded. Keywords in any case,
/// comments ignored.
fn css_loads(css: &str) -> Vec<(usize, usize)> {
    let low = without_comments(css).to_ascii_lowercase();
    let mut out = Vec::new();
    let trimmed = |from: usize, to: usize| {
        let inner = &css[from..to];
        let lead = inner.len() - inner.trim_start().len();
        let inner = inner.trim();
        let quoted = inner.len() >= 2
            && inner.starts_with(['"', '\''])
            && inner.ends_with(inner.chars().next().unwrap_or('"'));
        let start = from + lead + usize::from(quoted);
        (start, start + inner.len() - 2 * usize::from(quoted))
    };
    let mut at = 0;
    while let Some(i) = low[at..].find("url(") {
        let from = at + i + 4;
        let end = low[from..].find(')').map(|e| from + e).unwrap_or(css.len());
        out.push(trimmed(from, end));
        at = end;
    }
    let mut at = 0;
    while let Some(i) = low[at..].find("@import") {
        at += i + 7;
        let tail = low[at..].trim_start();
        let from = at + (low[at..].len() - tail.len());
        if let Some(quote) = tail.chars().next().filter(|c| *c == '"' || *c == '\'') {
            if let Some(end) = tail[1..].find(quote) {
                out.push((from + 1, from + 1 + end));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// A stylesheet's relative references, as they are from the page: `dir`
/// put in front of each. Remote and inert ones, and ones from the site
/// root, are as they were.
fn rebase_css(css: &str, dir: &str) -> String {
    if dir.is_empty() {
        return css.to_string();
    }
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    for (start, end) in css_loads(css) {
        if start < at || start > end {
            continue;
        }
        let url = &css[start..end];
        out.push_str(&css[at..start]);
        if !is_remote(url) && !is_inert(url) && !url.starts_with('/') {
            out.push_str(dir);
        }
        out.push_str(url);
        at = end;
    }
    out.push_str(&css[at..]);
    out
}

/// CSS as the body of a `<style>`: the element ends at the first `</style`,
/// even inside a CSS string, so that sequence is written with an escaped
/// slash, which CSS reads as the same character.
fn css_in_style(css: &str) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find("</style") {
        out.push_str(&css[at..at + i]);
        out.push_str("<\\/");
        at += i + 2;
    }
    out.push_str(&css[at..]);
    out
}

fn fetch(url: &str, browser: bool) -> Option<Vec<u8>> {
    let mut cmd = Command::new("curl");
    // https only and no redirects: the two hosts asked are the font
    // service's, and nothing it answers may send this elsewhere
    cmd.args(["-fsS", "--proto", "=https", "--max-time", "45"]);
    if browser {
        // without a browser's name the font service answers with TTF, not woff2
        cmd.args(["-A", UA]);
    }
    let out = cmd.arg(url).stderr(Stdio::null()).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// The characters the page shows: its text, with markup, styles and scripts
/// set aside and character references read as what they stand for. `None`
/// when a reference is not one this knows: a font cut down without its
/// character would show a gap, so such a page keeps the whole face.
fn used_chars(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut text = String::new();
    let mut at = 0;
    while let Some(off) = html[at..].find('<') {
        let open = at + off;
        text.push_str(&html[at..open]);
        let body = ["script", "style"]
            .iter()
            .find(|name| lower[open + 1..].starts_with(*name));
        let after = match body {
            Some(name) => lower[open..]
                .find(&format!("</{name}"))
                .map(|e| open + e + 2),
            None => Some(open),
        };
        at = after
            .and_then(|from| html[from..].find('>').map(|e| from + e + 1))
            .unwrap_or(html.len());
    }
    text.push_str(&html[at..]);
    let text = decode_references(&text)?;
    let set: BTreeSet<char> = text
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r' | '\t'))
        .collect();
    Some(set.into_iter().collect())
}

/// `&copy;`, `&#169;` and `&#xa9;` as the character. `None` for a named
/// reference outside the common ones below.
fn decode_references(text: &str) -> Option<String> {
    const NAMED: &[(&str, char)] = &[
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", '\u{a0}'),
        ("copy", '©'),
        ("reg", '®'),
        ("trade", '™'),
        ("mdash", '—'),
        ("ndash", '–'),
        ("hellip", '…'),
        ("lsquo", '‘'),
        ("rsquo", '’'),
        ("ldquo", '“'),
        ("rdquo", '”'),
        ("bull", '•'),
        ("middot", '·'),
        ("times", '×'),
        ("deg", '°'),
        ("euro", '€'),
        ("pound", '£'),
        ("laquo", '«'),
        ("raquo", '»'),
        ("larr", '←'),
        ("rarr", '→'),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let end = tail
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '#'))
            .map(|(n, _)| n)
            .unwrap_or(tail.len());
        let name = &tail[..end];
        let terminated = tail[end..].starts_with(';');
        if name.is_empty() || !terminated {
            // a bare ampersand, or text that only looks like a reference
            out.push('&');
            rest = tail;
            continue;
        }
        let ch = if let Some(num) = name.strip_prefix('#') {
            let code = match num.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => num.parse::<u32>().ok()?,
            };
            char::from_u32(code)?
        } else {
            NAMED.iter().find(|(n, _)| *n == name)?.1
        };
        out.push(ch);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Cut a woff2 down to `chars`; the original when no subsetter is at hand.
fn subset(raw: &[u8], chars: &str) -> Vec<u8> {
    let prefix: Vec<&str> = if on_path("pyftsubset") {
        vec!["pyftsubset"]
    } else if on_path("uvx") {
        vec!["uvx", "--from", "fonttools[woff]", "pyftsubset"]
    } else {
        return raw.to_vec();
    };
    let Some(dir) = private_dir() else {
        return raw.to_vec();
    };
    let cut = (|| -> Option<Vec<u8>> {
        let (src, dst, txt) = (dir.join("f.woff2"), dir.join("o.woff2"), dir.join("c.txt"));
        std::fs::write(&src, raw).ok()?;
        std::fs::write(&txt, chars).ok()?;
        let status = Command::new(prefix[0])
            .args(&prefix[1..])
            .arg(&src)
            .arg(format!("--text-file={}", txt.display()))
            .args(["--flavor=woff2", "--layout-features="])
            .arg(format!("--output-file={}", dst.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        std::fs::read(&dst).ok()
    })();
    let _ = std::fs::remove_dir_all(&dir);
    cut.unwrap_or_else(|| raw.to_vec())
}

/// A new directory only this user can enter. It is created, never adopted:
/// a directory someone else put at a guessable name in a shared temporary
/// directory could hold links that the writes below would follow.
fn private_dir() -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    for attempt in 0..16 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "offshoot-share-{}-{nanos:x}-{attempt}",
            std::process::id()
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Some(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// One `@font-face` from the font service's stylesheet.
#[derive(Debug, PartialEq, Eq)]
struct Face {
    family: String,
    style: String,
    weight: String,
    url: String,
}

fn css_value<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    let at = block.find(key)? + key.len();
    let rest = block[at..].trim_start().strip_prefix(':')?;
    let end = rest.find(';').unwrap_or(rest.len());
    Some(rest[..end].trim())
}

/// The latin faces of a Google Fonts stylesheet: each block is preceded by a
/// comment naming its script, and only `latin` is wanted.
fn latin_faces(css: &str) -> Vec<Face> {
    let mut out = Vec::new();
    let mut rest = css;
    while let Some(open) = rest.find("/*") {
        let Some(close) = rest[open..].find("*/") else {
            break;
        };
        let label = rest[open + 2..open + close].trim().to_string();
        rest = &rest[open + close + 2..];
        let Some(brace) = rest.find('{') else { break };
        if !rest[..brace].trim().starts_with("@font-face") {
            continue;
        }
        let Some(end) = rest[brace..].find('}') else {
            break;
        };
        let block = &rest[brace + 1..brace + end];
        rest = &rest[brace + end + 1..];
        if label != "latin" {
            continue;
        }
        let url = block.find("url(").and_then(|u| {
            let tail = &block[u + 4..];
            let stop = tail.find(')')?;
            let url = tail[..stop].trim().trim_matches(['\'', '"']);
            (url.starts_with("https://fonts.gstatic.com/") && url.ends_with(".woff2"))
                .then(|| url.to_string())
        });
        let (Some(url), Some(family)) = (url, css_value(block, "font-family")) else {
            continue;
        };
        // these are written into a stylesheet of the bundle: a name, a
        // keyword and a number or two, and nothing that could end a string
        // or the element
        let plain = |v: &str| {
            !v.is_empty()
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        };
        let family = family.trim_matches(['\'', '"']);
        let style = css_value(block, "font-style").unwrap_or("normal");
        let weight = css_value(block, "font-weight").unwrap_or("400");
        if !plain(family) || !plain(style) || !plain(weight) {
            continue;
        }
        out.push(Face {
            family: family.to_string(),
            style: style.to_string(),
            weight: weight.to_string(),
            url,
        });
    }
    out
}

/// Replace the page's Google Fonts links with the faces themselves. Each
/// stylesheet is taken on its own, and its link goes only when every latin
/// face it names was embedded: one that could not be fetched stays a link,
/// so the bundle is reported as still loading it. Returns the page and,
/// when fonts were embedded, their size before and after cutting down.
fn inline_google_fonts(
    html: String,
    fetch: &dyn Fn(&str, bool) -> Option<Vec<u8>>,
) -> (String, Option<(usize, usize)>) {
    let all = tags(&html);
    let is_sheet = |t: &Tag| {
        t.name == "link"
            && t.attr("href")
                .is_some_and(|h| h.starts_with("https://fonts.googleapis.com/css"))
    };
    if !all.iter().any(is_sheet) {
        return (html, None);
    }
    // text a stylesheet generates (`content:`) is not in the markup, so
    // a page that has any keeps its whole faces
    let generates = html.to_ascii_lowercase().contains("content:");
    let chars = if generates { None } else { used_chars(&html) };
    let (mut before, mut after) = (0, 0);
    // each embedded stylesheet, by where its link starts: what replaces it
    let mut embedded_at: Vec<(usize, String)> = Vec::new();
    let mut kept = 0;
    for link in all.iter().filter(|t| is_sheet(t)) {
        let href = link.attr("href").unwrap_or_default();
        let wanted = fetch(href, true)
            .and_then(|b| String::from_utf8(b).ok())
            .map(|css| latin_faces(&css))
            .unwrap_or_default();
        let mut embedded = Vec::new();
        let (mut raw_size, mut cut_size) = (0, 0);
        for face in &wanted {
            let Some(raw) = fetch(&face.url, false) else {
                break;
            };
            let cut = match &chars {
                Some(chars) => subset(&raw, chars),
                None => raw.clone(),
            };
            raw_size += raw.len();
            cut_size += cut.len();
            embedded.push(format!(
                "@font-face{{font-family:'{}';font-style:{};font-weight:{};font-display:swap;\
                 src:url(data:font/woff2;base64,{}) format('woff2')}}",
                face.family,
                face.style,
                face.weight,
                base64(&cut)
            ));
        }
        if wanted.is_empty() || embedded.len() != wanted.len() {
            kept += 1;
            continue;
        }
        before += raw_size;
        after += cut_size;
        // where the link was, and under the condition it had
        let media = link
            .attr("media")
            .filter(|m| !m.trim().is_empty())
            .map(|m| attr_text("media", m))
            .unwrap_or_default();
        embedded_at.push((
            link.start,
            format!(
                "<style{media}>\n/* Fonts embedded as data URIs, cut down to the characters \
                 this page\n   uses. Nothing is fetched from the network. */\n{}\n</style>",
                embedded.join("\n")
            ),
        ));
    }
    if embedded_at.is_empty() {
        return (html, None);
    }
    // Each embedded stylesheet's link becomes its faces, in place. The
    // hints that only served the font service go once no stylesheet is
    // left to need one: a preconnect or dns-prefetch to one of its two
    // origins, and nothing else that merely mentions them.
    let font_origin = |h: &str| {
        let h = h.trim().trim_end_matches('/');
        ["fonts.googleapis.com", "fonts.gstatic.com"]
            .iter()
            .any(|host| h == format!("https://{host}") || h == format!("//{host}"))
    };
    let mut page = String::with_capacity(html.len());
    let mut at = 0;
    for tag in &all {
        if tag.start < at {
            continue;
        }
        let block = embedded_at.iter().find(|(start, _)| *start == tag.start);
        let hint = kept == 0
            && tag.name == "link"
            && tag.attr("rel").is_some_and(|r| {
                r.to_ascii_lowercase()
                    .split_whitespace()
                    .any(|w| w == "preconnect" || w == "dns-prefetch")
            })
            && tag.attr("href").is_some_and(font_origin);
        if block.is_some() || hint {
            page.push_str(&html[at..tag.start]);
            if let Some((_, block)) = block {
                page.push_str(block);
            }
            at = tag.end;
        }
    }
    page.push_str(&html[at..]);
    (page, Some((before, after)))
}

/// A fragment becomes a document, so a browser reads it as UTF-8 and at
/// the device's width.
fn ensure_document(html: String, title: &str) -> String {
    if tags(&html).iter().any(|t| t.name == "html") {
        return html;
    }
    let title: String = title
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let has_title = tags(&html).iter().any(|t| t.name == "title");
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n{}\
         <style>*,*::before,*::after{{box-sizing:border-box}}\
         html{{-webkit-text-size-adjust:100%}}img,svg{{max-width:100%}}</style>\n\
         </head>\n<body>\n{html}\n</body>\n</html>\n",
        if has_title {
            String::new()
        } else {
            format!("<title>{}</title>\n", escape(&title))
        }
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

/// The URLs of a `srcset`. A candidate is a URL, then descriptors up to a
/// comma; the URL itself runs to whitespace and may hold commas (a data
/// URL does), so the value is not split on them.
fn srcset_urls(set: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = set;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.is_empty() {
            return out;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let url = &rest[..end];
        rest = &rest[end..];
        match url.strip_suffix(',') {
            // no descriptors: the comma ended the candidate
            Some(url) => out.push(url.trim_end_matches(',')),
            None => {
                out.push(url);
                // the descriptors, up to the comma that ends them
                rest = rest.find(',').map(|i| &rest[i + 1..]).unwrap_or("");
            }
        }
    }
}

/// What the bundle would still fetch: `(remote URLs, local files it does
/// not carry)`. Links a reader follows (`<a href>`) are not loads.
fn leftovers(html: &str) -> (Vec<String>, Vec<String>) {
    let mut remote = BTreeSet::new();
    let mut dangling = BTreeSet::new();
    let mut note = |url: &str| {
        if is_remote(url) {
            remote.insert(url.trim().to_string());
        } else if !is_inert(url) {
            dangling.insert(url.trim().to_string());
        }
    };
    for tag in tags(html) {
        match tag.name.as_str() {
            "a" | "area" | "base" | "form" => continue,
            // only the links that load something
            "link" => {
                let rel = tag.attr("rel").unwrap_or("").to_ascii_lowercase();
                let loads = ["stylesheet", "icon", "preload", "modulepreload", "manifest"]
                    .iter()
                    .any(|w| rel.split_whitespace().any(|r| r == *w));
                if !loads {
                    continue;
                }
            }
            _ => {}
        }
        for key in ["src", "href", "poster", "data"] {
            if let Some(v) = tag.attr(key) {
                note(v);
            }
        }
        if let Some(set) = tag.attr("srcset") {
            for url in srcset_urls(set) {
                note(url);
            }
        }
    }
    // stylesheets, inline now: `url(...)` and `@import` where CSS is read,
    // which is a `<style>` body or a `style` attribute and nowhere else
    let lower = html.to_ascii_lowercase();
    let mut sheets: Vec<String> = Vec::new();
    for tag in tags(html) {
        if tag.name == "style" {
            let end = end_tag(&lower, tag.end, "style").unwrap_or(html.len());
            sheets.push(html[tag.end..end].to_string());
        }
        if let Some(value) = tag.attr("style") {
            sheets.push(value.to_string());
        }
    }
    for css in &sheets {
        for (start, end) in css_loads(css) {
            note(&css[start..end]);
        }
    }
    (remote.into_iter().collect(), dangling.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_read_with_either_quote_and_scripts_are_not_markup() {
        let html = "<!-- <img src=x> --><link rel='stylesheet' href=\"a.css\">\
                    <script>if (a < b) { x = '<img src=y>' }</script><img src=z.png alt>";
        let found = tags(html);
        let names: Vec<&str> = found.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["link", "script", "img"]);
        assert_eq!(found[0].attr("href"), Some("a.css"));
        assert_eq!(found[2].attr("src"), Some("z.png"));
        assert_eq!(found[2].attr("alt"), Some(""));
    }

    #[test]
    fn local_assets_are_inlined_and_nothing_escapes_the_page_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let site = tmp.path().join("site");
        std::fs::create_dir_all(site.join("css")).unwrap();
        std::fs::write(site.join("css/a.css"), "body{color:red}").unwrap();
        std::fs::write(site.join("app.js"), "let x = 1;").unwrap();
        std::fs::write(site.join("dot.png"), [0x89, b'P', b'N', b'G']).unwrap();
        std::fs::write(tmp.path().join("secret.css"), "nope").unwrap();
        let html = "<link rel=\"stylesheet\" href=\"css/a.css\">\
                    <link rel='stylesheet' href='../secret.css'>\
                    <script src=\"app.js\"></script>\
                    <img src=\"dot.png\" alt=\"a dot\">\
                    <a href=\"https://example.com/\">out</a>";
        let out = inline_local(html, &site);
        assert!(out.contains("<style>\nbody{color:red}\n</style>"), "{out}");
        assert!(out.contains("<script>\nlet x = 1;\n</script>"), "{out}");
        assert!(
            out.contains("src=\"data:image/png;base64,iVBORw==\""),
            "{out}"
        );
        assert!(out.contains("alt=\"a dot\""), "{out}");
        assert!(
            !out.contains("nope"),
            "a file outside the page's directory was read"
        );
        let (remote, dangling) = leftovers(&out);
        assert!(
            remote.is_empty(),
            "a link to follow is not a load: {remote:?}"
        );
        assert_eq!(dangling, ["../secret.css"]);
    }

    #[test]
    fn what_is_still_fetched_is_named() {
        let html = "<script src=\"https://cdn.example/x.js\"></script>\
                    <style>@import \"//fonts.example/f.css\"; a{background:url('img/bg.png')}</style>\
                    <img src=\"data:image/png;base64,AA==\"><a href=\"#top\">up</a>";
        let (remote, dangling) = leftovers(html);
        assert_eq!(
            remote,
            ["//fonts.example/f.css", "https://cdn.example/x.js"]
        );
        assert_eq!(dangling, ["img/bg.png"]);
    }

    #[test]
    fn only_the_latin_faces_of_a_font_stylesheet_are_taken() {
        let css = "/* cyrillic */\n@font-face {\n  font-family: 'Inter';\n  font-style: normal;\n  \
                   font-weight: 400;\n  src: url(https://fonts.gstatic.com/s/inter/c.woff2) format('woff2');\n}\n\
                   /* latin */\n@font-face {\n  font-family: 'Inter';\n  font-style: italic;\n  \
                   font-weight: 100 900;\n  src: url(https://fonts.gstatic.com/s/inter/l.woff2) format('woff2');\n}\n";
        assert_eq!(
            latin_faces(css),
            [Face {
                family: "Inter".to_string(),
                style: "italic".to_string(),
                weight: "100 900".to_string(),
                url: "https://fonts.gstatic.com/s/inter/l.woff2".to_string(),
            }]
        );
    }

    #[test]
    fn a_fragment_becomes_a_document_and_a_document_is_left_alone() {
        let doc = ensure_document("<p>hi</p>".to_string(), "my deck");
        assert!(doc.starts_with("<!doctype html>"));
        assert!(doc.contains("<title>My Deck</title>"));
        let whole = "<html><body>x</body></html>".to_string();
        assert_eq!(ensure_document(whole.clone(), "t"), whole);
    }

    #[test]
    fn the_characters_a_page_shows_exclude_its_scripts() {
        assert_eq!(
            used_chars("<p>ab</p><script>zzz</script><b>a c</b>").as_deref(),
            Some(" abc")
        );
    }

    #[test]
    fn character_references_are_the_characters_they_stand_for() {
        assert_eq!(
            used_chars("<p>&copy; &#169;&#xA9; a&amp;b R&D</p>").as_deref(),
            Some(" &DRab©")
        );
        // one this does not know: the page keeps its whole font
        assert_eq!(used_chars("<p>&CounterClockwiseContourIntegral;</p>"), None);
    }

    #[test]
    fn a_stylesheet_keeps_its_condition_and_cannot_close_its_element() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("print.css"),
            "p::after{content:\"</STYLE>\"}",
        )
        .unwrap();
        let out = inline_local(
            "<link rel=stylesheet media=print href=print.css><p>x</p>",
            tmp.path(),
        );
        assert!(
            out.starts_with("<style media=\"print\">\np::after{content:\"<\\/STYLE>\"}\n</style>"),
            "{out}"
        );
    }

    #[test]
    fn a_deferred_script_stays_deferred() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("app.js"), "go()").unwrap();
        std::fs::write(tmp.path().join("tail.js"), "'</script>'").unwrap();
        let out = inline_local(
            "<script defer src=\"app.js\"></script><script src=tail.js></script>",
            tmp.path(),
        );
        assert_eq!(
            out,
            "<script defer src=\"data:text/javascript;base64,Z28oKQ==\"></script>\
             <script src=\"data:text/javascript;base64,Jzwvc2NyaXB0Pic=\"></script>"
        );
        assert_eq!(leftovers(&out), (vec![], vec![]));
    }

    #[test]
    fn a_file_name_is_read_out_of_its_url_and_text_is_not_markup() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("my photo.png"), [1u8]).unwrap();
        std::fs::write(tmp.path().join("dot.png"), [1u8]).unwrap();
        let html = "<img src=\"my%20photo.png\"><textarea><img src=\"dot.png\"></textarea>";
        let out = inline_local(html, tmp.path());
        assert!(
            out.starts_with("<img src=\"data:image/png;base64,AQ==\">"),
            "{out}"
        );
        assert!(
            out.ends_with("<textarea><img src=\"dot.png\"></textarea>"),
            "{out}"
        );
        assert_eq!(leftovers(&out), (vec![], vec![]));
    }

    #[test]
    fn a_stylesheet_in_a_folder_still_names_its_own_neighbours() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("css")).unwrap();
        std::fs::write(
            tmp.path().join("css/site.css"),
            "@import \"theme.css\"; /* url(old.png) */ a{background:URL( 'img/bg.png' )} \
             b{background:url(/root.png)} c{background:url(https://x.example/c.png)}",
        )
        .unwrap();
        let out = inline_local("<link rel=stylesheet href=css/site.css>", tmp.path());
        assert!(out.contains("@import \"css/theme.css\""), "{out}");
        assert!(out.contains("URL( 'css/img/bg.png' )"), "{out}");
        assert!(out.contains("url(/root.png)"), "{out}");
        let (remote, dangling) = leftovers(&out);
        assert_eq!(remote, ["https://x.example/c.png"]);
        // the comment's file is not a load
        assert_eq!(dangling, ["/root.png", "css/img/bg.png", "css/theme.css"]);
    }

    #[test]
    fn a_module_that_imports_stays_a_file_and_a_fallback_stays_one() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("main.js"), "import './util.js';").unwrap();
        std::fs::write(tmp.path().join("old.js"), "legacy()").unwrap();
        let html = "<script type=module src=main.js></script>\
                    <script nomodule src=old.js></script>";
        let out = inline_local(html, tmp.path());
        assert!(
            out.starts_with("<script type=module src=main.js></script>"),
            "{out}"
        );
        assert!(
            out.contains("<script nomodule src=\"data:text/javascript;base64,"),
            "{out}"
        );
        assert_eq!(leftovers(&out).1, ["main.js"]);
    }

    #[test]
    fn attributes_and_end_tags_are_read_as_html_reads_them() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a&b.png"), [1u8]).unwrap();
        std::fs::write(tmp.path().join("dot.png"), [1u8]).unwrap();
        let html = "<img src=\"a&amp;b.png\" alt=\"R&amp;D\">\
                    <textarea></textarea-note><img src=\"dot.png\"></textarea>";
        let out = inline_local(html, tmp.path());
        assert!(
            out.starts_with("<img src=\"data:image/png;base64,AQ==\" alt=\"R&amp;D\">"),
            "{out}"
        );
        assert!(out.ends_with("<img src=\"dot.png\"></textarea>"), "{out}");
        assert_eq!(
            srcset_urls("data:image/png;base64,AA== 1x, big.png 2x,small.png"),
            ["data:image/png;base64,AA==", "big.png", "small.png"]
        );
    }

    #[test]
    fn only_css_is_read_as_css_and_in_any_case() {
        let html = "<p>Use url(example.png) here.</p><!-- url(c.png) -->\
                    <script>let s = 'url(s.png)';</script>\
                    <style>body{background:URL(https://example.com/bg.png)}\
                    @IMPORT 'more.css';</style><p style=\"background:url(p.png)\">x</p>";
        let (remote, dangling) = leftovers(html);
        assert_eq!(remote, ["https://example.com/bg.png"]);
        assert_eq!(dangling, ["more.css", "p.png"]);
    }

    #[test]
    fn each_font_stylesheet_is_embedded_or_left_as_a_link() {
        let sheet = |family: &str| {
            format!(
                "/* latin */\n@font-face {{\n  font-family: '{family}';\n  \
                 src: url(https://fonts.gstatic.com/s/{family}.woff2) format('woff2');\n}}\n"
            )
        };
        let html = "<head><script>const marker = \"</head>\";</script>\
                    <link rel=preconnect href=\"https://fonts.gstatic.com\">\
                    <link rel=stylesheet href=\"local.css?from=fonts.gstatic.com\">\
                    <link rel=stylesheet media=print href=\"https://fonts.googleapis.com/css2?family=Inter\">\
                    <link rel=stylesheet href=\"https://fonts.googleapis.com/css2?family=Roboto\">\
                    </head><p>&unknownreference;</p>"
            .to_string();
        // Roboto's file cannot be fetched
        let fetch = |url: &str, _: bool| -> Option<Vec<u8>> {
            match url {
                u if u.ends_with("family=Inter") => Some(sheet("Inter").into_bytes()),
                u if u.ends_with("family=Roboto") => Some(sheet("Roboto").into_bytes()),
                u if u.ends_with("Inter.woff2") => Some(b"font".to_vec()),
                _ => None,
            }
        };
        let (out, sizes) = inline_google_fonts(html.clone(), &fetch);
        assert_eq!(sizes, Some((4, 4)));
        assert!(out.contains("font-family:'Inter'"), "{out}");
        assert!(!out.contains("family=Inter"), "{out}");
        assert!(out.contains("family=Roboto"), "{out}");
        assert!(out.contains("rel=preconnect"), "{out}");
        let (remote, _) = leftovers(&out);
        assert_eq!(remote, ["https://fonts.googleapis.com/css2?family=Roboto"]);
        // with both fetched, nothing of the font service is left
        let fetch = |url: &str, _: bool| -> Option<Vec<u8>> {
            match url {
                u if u.ends_with("family=Inter") => Some(sheet("Inter").into_bytes()),
                u if u.ends_with("family=Roboto") => Some(sheet("Roboto").into_bytes()),
                _ => Some(b"font".to_vec()),
            }
        };
        let (out, _) = inline_google_fonts(html, &fetch);
        assert_eq!(
            leftovers(&out),
            (vec![], vec!["local.css?from=fonts.gstatic.com".to_string()]),
            "a stylesheet that only mentions the font host is not the font service's"
        );
        assert!(!out.contains("rel=preconnect"), "{out}");
        // in place, under the link's own condition, and not inside the script
        assert!(
            out.contains("const marker = \"</head>\";</script>"),
            "{out}"
        );
        assert!(
            out.contains("<style media=\"print\">\n/* Fonts embedded"),
            "{out}"
        );
    }

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
    }
}

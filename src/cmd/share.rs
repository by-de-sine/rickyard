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

    let html =
        std::fs::read_to_string(&src).with_context(|| format!("reading {}", src.display()))?;
    let base = src.parent().unwrap_or(Path::new("."));
    let html = inline_local(&html, base);
    let (html, fonts) = inline_google_fonts(html);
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

/// Every opening tag, in order. Comments, and the bodies of `<script>` and
/// `<style>`, are skipped: a `<` in there is not markup.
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
            attrs.push((key, value));
        }
        let Some(end) = closed else {
            break;
        };
        i = end;
        if name == "script" || name == "style" {
            let close = format!("</{name}");
            if let Some(e) = lower[end..].find(&close) {
                i = end + e;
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
    let base = base.canonicalize().ok()?;
    let path = base.join(rel).canonicalize().ok()?;
    (path.is_file() && path.starts_with(&base)).then_some(path)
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
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .map(|css| (tag.end, format!("<style>\n{css}\n</style>")))
            }
            "script" => tag
                .attr("src")
                .filter(|s| !is_remote(s))
                .and_then(|s| under_base(base, s))
                .and_then(|p| std::fs::read_to_string(p).ok())
                // an inlined `</script>` would end the element early
                .filter(|js| !js.to_ascii_lowercase().contains("</script"))
                .and_then(|js| {
                    let close = lower[tag.end..].find("</script")?;
                    let after = html[tag.end + close..].find('>')?;
                    let kind = tag
                        .attr("type")
                        .map(|t| format!(" type=\"{t}\""))
                        .unwrap_or_default();
                    Some((
                        tag.end + close + after + 1,
                        format!("<script{kind}>\n{js}\n</script>"),
                    ))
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
                        } else if v.is_empty() {
                            rebuilt.push_str(&format!(" {k}"));
                        } else {
                            rebuilt.push_str(&format!(" {k}=\"{}\"", v.replace('"', "&quot;")));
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

fn fetch(url: &str, browser: bool) -> Option<Vec<u8>> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--max-time", "45"]);
    if browser {
        // without a browser's name the font service answers with TTF, not woff2
        cmd.args(["-A", UA]);
    }
    let out = cmd.arg(url).stderr(Stdio::null()).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// The characters the page shows: its text, with markup, styles and scripts
/// set aside.
fn used_chars(html: &str) -> String {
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
    let set: BTreeSet<char> = text
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r' | '\t'))
        .collect();
    set.into_iter().collect()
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
    let dir = std::env::temp_dir().join(format!("offshoot-share-{}", std::process::id()));
    let cut = (|| -> Option<Vec<u8>> {
        std::fs::create_dir_all(&dir).ok()?;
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
            (url.starts_with("https://") && url.ends_with(".woff2")).then(|| url.to_string())
        });
        let (Some(url), Some(family)) = (url, css_value(block, "font-family")) else {
            continue;
        };
        out.push(Face {
            family: family.trim_matches(['\'', '"']).to_string(),
            style: css_value(block, "font-style")
                .unwrap_or("normal")
                .to_string(),
            weight: css_value(block, "font-weight").unwrap_or("400").to_string(),
            url,
        });
    }
    out
}

/// Replace the page's Google Fonts link with the faces themselves. Returns
/// the page and, when fonts were embedded, their size before and after
/// cutting down.
fn inline_google_fonts(html: String) -> (String, Option<(usize, usize)>) {
    let all = tags(&html);
    let Some(link) = all.iter().find(|t| {
        t.name == "link"
            && t.attr("href")
                .is_some_and(|h| h.starts_with("https://fonts.googleapis.com/css2"))
    }) else {
        return (html, None);
    };
    let href = link.attr("href").unwrap_or_default().replace("&amp;", "&");
    let Some(css) = fetch(&href, true).and_then(|b| String::from_utf8(b).ok()) else {
        return (html, None);
    };
    let chars = used_chars(&html);
    let (mut before, mut after) = (0, 0);
    let mut faces = Vec::new();
    for face in latin_faces(&css) {
        let Some(raw) = fetch(&face.url, false) else {
            continue;
        };
        let cut = subset(&raw, &chars);
        before += raw.len();
        after += cut.len();
        faces.push(format!(
            "@font-face{{font-family:'{}';font-style:{};font-weight:{};font-display:swap;\
             src:url(data:font/woff2;base64,{}) format('woff2')}}",
            face.family,
            face.style,
            face.weight,
            base64(&cut)
        ));
    }
    if faces.is_empty() {
        return (html, None);
    }
    // the font links, and the preconnects that only served them, go
    let mut stripped = String::with_capacity(html.len());
    let mut at = 0;
    for tag in &all {
        let font_host = tag.name == "link"
            && tag.attr("href").is_some_and(|h| {
                h.contains("fonts.googleapis.com") || h.contains("fonts.gstatic.com")
            });
        if font_host && tag.start >= at {
            stripped.push_str(&html[at..tag.start]);
            at = tag.end;
        }
    }
    stripped.push_str(&html[at..]);
    let block = format!(
        "<style>\n/* Fonts embedded as data URIs, cut down to the characters this page\n   \
         uses. Nothing is fetched from the network. */\n{}\n</style>\n",
        faces.join("\n")
    );
    let lower = stripped.to_ascii_lowercase();
    let page = match lower.find("</head>") {
        Some(i) => format!("{}{block}{}", &stripped[..i], &stripped[i..]),
        None => format!("{block}{stripped}"),
    };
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
            for candidate in set.split(',') {
                if let Some(url) = candidate.split_whitespace().next() {
                    note(url);
                }
            }
        }
    }
    // stylesheets: url(...) and @import, inline now
    let mut rest = html;
    while let Some(i) = rest.find("url(") {
        let tail = &rest[i + 4..];
        let end = tail.find(')').unwrap_or(tail.len());
        let url = tail[..end].trim().trim_matches(['\'', '"']);
        note(url);
        rest = &tail[end..];
    }
    let mut rest = html;
    while let Some(i) = rest.find("@import") {
        let tail = rest[i + 7..].trim_start();
        if let Some(quote) = tail.chars().next().filter(|c| *c == '"' || *c == '\'') {
            if let Some(end) = tail[1..].find(quote) {
                note(&tail[1..1 + end]);
            }
        }
        rest = &rest[i + 7..];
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
            used_chars("<p>ab</p><script>zzz</script><b>a c</b>"),
            " abc"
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

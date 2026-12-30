//! The forge: one question, "which pull requests does this repository
//! have, by head branch and head commit". GitHub through `gh` (or the
//! user's `[forge] gh` command) when it is on `PATH`, else the REST API with
//! `GITHUB_TOKEN` through `curl`; `none` when there is no forge to ask,
//! which `ls` reports as `no-github`.

use crate::config::expand_tilde;
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::git;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone)]
pub struct Pr {
    pub number: u64,
    pub state: PrState,
    pub url: String,
    pub head_ref: String,
    pub head_sha: String,
    pub title: String,
    /// Opened from another repository (a fork).
    pub fork: bool,
}

pub trait Forge {
    fn name(&self) -> &'static str;
    /// Every PR the repository has, open or not. `worktree` is any checkout of it.
    fn prs(&self, worktree: &Path) -> Result<Vec<Pr>>;
}

pub struct NoForge;

impl Forge for NoForge {
    fn name(&self) -> &'static str {
        "none"
    }
    fn prs(&self, _worktree: &Path) -> Result<Vec<Pr>> {
        Ok(Vec::new())
    }
}

pub struct GitHub {
    pub gh: Gh,
}

/// How `gh` is called: `gh`, or the user's `[forge] gh` command, a prefix
/// that picks a token for the repository's owner, say. Every `gh` call the
/// tool makes goes through this, and gets `RICKYARD_GH_OWNER` in its
/// environment when the owner the call is for is known.
#[derive(Debug, Clone)]
pub struct Gh {
    program: String,
    args: Vec<String>,
}

impl Gh {
    pub fn from_config(user: &crate::config::UserConfig) -> Result<Gh> {
        let line = user.forge.gh().unwrap_or("gh");
        let mut words =
            shell_words::split(line).with_context(|| format!("[forge] gh = {line:?}"))?;
        if words.first().is_none_or(|w| w.is_empty()) {
            return Err(anyhow!("[forge] gh names no program"));
        }
        let mut program = expand_tilde(&words.remove(0))
            .to_string_lossy()
            .into_owned();
        // `./gh-wrapper` is relative to where the user stands; the calls
        // below run from inside a checkout, so it is made whole here
        if program.contains('/') && !Path::new(&program).is_absolute() {
            if let Ok(cwd) = std::env::current_dir() {
                program = cwd.join(&program).to_string_lossy().into_owned();
            }
        }
        // and so is a wrapper named as an argument (`sh ./gh-wrapper`):
        // one that is a file from here is that file wherever gh runs
        for arg in &mut words {
            if arg.starts_with("./") || arg.starts_with("../") {
                if let Ok(real) = Path::new(arg.as_str()).canonicalize() {
                    *arg = real.to_string_lossy().into_owned();
                }
            }
        }
        Ok(Gh {
            program,
            args: words,
        })
    }

    /// Is the program there to run?
    pub fn available(&self) -> bool {
        if self.program.contains('/') {
            Path::new(&self.program).is_file()
        } else {
            crate::runtime::on_path(&self.program)
        }
    }

    pub fn cmd(&self, owner: Option<&str>) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args);
        match owner {
            Some(o) => c.env("RICKYARD_GH_OWNER", o),
            None => c.env_remove("RICKYARD_GH_OWNER"),
        };
        c
    }
}

/// Far past any repository this is meant for; a bound, not a page size.
const PR_LIMIT: &str = "10000";
const MAX_PAGES: u32 = 100;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPr {
    number: u64,
    state: String,
    url: String,
    head_ref_name: String,
    head_ref_oid: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    is_cross_repository: bool,
}

#[derive(Deserialize)]
struct RestPr {
    number: u64,
    state: String,
    html_url: String,
    merged_at: Option<String>,
    head: RestHead,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
struct RestHead {
    #[serde(rename = "ref")]
    r#ref: String,
    sha: String,
    /// Null once a fork has been deleted.
    repo: Option<RestRepo>,
}

#[derive(Deserialize)]
struct RestRepo {
    full_name: String,
}

impl Forge for GitHub {
    fn name(&self) -> &'static str {
        "github"
    }

    fn prs(&self, worktree: &Path) -> Result<Vec<Pr>> {
        if self.gh.available() {
            let named = github_repo(worktree);
            let mut cmd = self.gh.cmd(named.as_ref().map(|(o, _)| o.as_str()));
            // named, so that `GH_REPO` cannot answer for another repository
            if let Some((owner, repo)) = &named {
                cmd.env("GH_REPO", format!("{owner}/{repo}"));
            } else {
                cmd.env_remove("GH_REPO");
            }
            let out = cmd
                .args([
                    "pr",
                    "list",
                    "--state",
                    "all",
                    // gh pages through the API until it has this many
                    "--limit",
                    PR_LIMIT,
                    "--json",
                    "number,state,url,headRefName,headRefOid,title,isCrossRepository",
                ])
                .current_dir(worktree)
                .output()
                .context("running gh pr list")?;
            if !out.status.success() {
                return Err(anyhow!(
                    "gh pr list failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let prs: Vec<GhPr> =
                serde_json::from_slice(&out.stdout).context("parsing gh pr list")?;
            return Ok(prs
                .into_iter()
                .map(|p| Pr {
                    number: p.number,
                    state: match p.state.as_str() {
                        "MERGED" => PrState::Merged,
                        "CLOSED" => PrState::Closed,
                        _ => PrState::Open,
                    },
                    url: p.url,
                    head_ref: p.head_ref_name,
                    head_sha: p.head_ref_oid,
                    title: p.title,
                    fork: p.is_cross_repository,
                })
                .collect());
        }
        let token = std::env::var("GITHUB_TOKEN")
            .map_err(|_| anyhow!("neither gh on PATH nor GITHUB_TOKEN set"))?;
        let (owner, repo) =
            github_repo(worktree).ok_or_else(|| anyhow!("origin is not a github.com remote"))?;
        let mut prs: Vec<RestPr> = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch = rest_page(&token, &owner, &repo, page)?;
            let last = batch.len() < 100;
            prs.extend(batch);
            if last {
                break;
            }
        }
        let here = format!("{owner}/{repo}");
        Ok(prs
            .into_iter()
            .map(|p| Pr {
                fork: p
                    .head
                    .repo
                    .as_ref()
                    .is_none_or(|r| !r.full_name.eq_ignore_ascii_case(&here)),
                number: p.number,
                state: if p.merged_at.is_some() {
                    PrState::Merged
                } else if p.state == "closed" {
                    PrState::Closed
                } else {
                    PrState::Open
                },
                url: p.html_url,
                head_ref: p.head.r#ref,
                head_sha: p.head.sha,
                title: p.title,
            })
            .collect())
    }
}

/// One page of the REST list.
fn rest_page(token: &str, owner: &str, repo: &str, page: u32) -> Result<Vec<RestPr>> {
    // The token goes in on stdin (`-H @-`), never on the command line,
    // where `ps` would show it to every user of the machine.
    let mut child = Command::new("curl")
        .args([
            "-fsS",
            "-H",
            "@-",
            "-H",
            "Accept: application/vnd.github+json",
            &format!(
                "https://api.github.com/repos/{owner}/{repo}/pulls?state=all&per_page=100&page={page}"
            ),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    child
        .stdin
        .take()
        .context("curl stdin")?
        .write_all(format!("Authorization: Bearer {token}\n").as_bytes())
        .context("handing curl the token")?;
    let out = child.wait_with_output().context("running curl")?;
    if !out.status.success() {
        return Err(anyhow!(
            "GitHub API request failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).context("parsing pulls")
}

/// `owner/repo` from a github.com origin URL.
pub fn github_repo(worktree: &Path) -> Option<(String, String)> {
    let url = git::probe(worktree, &["remote", "get-url", "origin"])?;
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    let (owner, repo) = rest.split_once('/')?;
    Some((owner.to_string(), repo.to_string()))
}

/// `forge = "auto" | "github" | "none"`; `DEV_FORGE` overrides.
pub fn select(user: &crate::config::UserConfig, worktree: &Path) -> Result<Box<dyn Forge>> {
    let choice = std::env::var("DEV_FORGE").unwrap_or_else(|_| user.forge.provider().to_string());
    let gh = Gh::from_config(user)?;
    match choice.as_str() {
        "none" => Ok(Box::new(NoForge)),
        "github" => Ok(Box::new(GitHub { gh })),
        "" | "auto" => {
            let is_github = github_repo(worktree).is_some();
            let can_ask = gh.available() || std::env::var_os("GITHUB_TOKEN").is_some();
            if is_github && can_ask {
                Ok(Box::new(GitHub { gh }))
            } else {
                Ok(Box::new(NoForge))
            }
        }
        other => Err(anyhow!("forge = {other:?}; one of auto, github, none")),
    }
}

/// The PR for a task: matched by branch, then by head commit, so a
/// detached worktree still finds its PR. Open beats merged beats closed
/// when several match. A branch name alone is weak evidence, so a fork's PR
/// never matches by it, and a finished PR does only when `covers` says the
/// task's commits are that PR's.
pub fn find<'a>(
    prs: &'a [Pr],
    branch: Option<&str>,
    head: &str,
    covers: impl Fn(&Pr) -> bool,
) -> Option<&'a Pr> {
    let rank = |p: &Pr| match p.state {
        PrState::Open => 0,
        PrState::Merged => 1,
        PrState::Closed => 2,
    };
    let by_branch = branch.and_then(|b| {
        prs.iter()
            .filter(|p| p.head_ref == b && !p.fork)
            .filter(|p| p.state == PrState::Open || covers(p))
            .min_by_key(|p| rank(p))
    });
    by_branch.or_else(|| {
        prs.iter()
            .filter(|p| p.head_sha == head)
            .min_by_key(|p| rank(p))
    })
}

/// A new GitHub repository, through `gh`: `owner/name`, private unless
/// `public`. The owner defaults to the account `gh` is logged in as. Returns
/// the clone URL. Only `gh` creates one: the REST route needs to know whether
/// the owner is a user or an organisation, and `gh` already does.
pub fn create_github_repo(
    gh: &Gh,
    owner: Option<&str>,
    name: &str,
    public: bool,
    cwd: &Path,
) -> Result<String> {
    if !gh.available() {
        return Err(anyhow!(
            "gh is not installed, so no repository was created (--remote <url> names one that exists)"
        ));
    }
    let owner = match owner {
        Some(o) => o.to_string(),
        None => {
            let out = gh
                .cmd(None)
                .args(["api", "user", "-q", ".login"])
                .output()
                .context("running gh api user")?;
            let login = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() || login.is_empty() {
                return Err(anyhow!(
                    "gh is not logged in, so there is no owner to create it under (--owner names one)"
                ));
            }
            login
        }
    };
    let out = gh
        .cmd(Some(&owner))
        .args([
            "repo",
            "create",
            &format!("{owner}/{name}"),
            if public { "--public" } else { "--private" },
        ])
        .current_dir(cwd)
        .output()
        .context("running gh repo create")?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let last = why.trim().lines().last().unwrap_or("").to_string();
        let denied = [
            "403",
            "permission",
            "forbidden",
            "not accessible",
            "not authorized",
        ]
        .iter()
        .any(|w| why.to_lowercase().contains(w));
        return Err(anyhow!(
            "{}",
            if denied {
                format!("your token cannot create a repository under {owner} ({last})")
            } else {
                format!("could not create {owner}/{name}: {last}")
            }
        ));
    }
    // the host the repository was created on: `gh` prints its URL, and
    // otherwise creates on `GH_HOST` or github.com
    let created = String::from_utf8_lossy(&out.stdout);
    let host = created
        .trim()
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("GH_HOST").ok().filter(|h| !h.is_empty()))
        .unwrap_or_else(|| "github.com".to_string());
    // the transport the user chose for `gh`, because that is the one they
    // have credentials for
    let ssh = gh
        .cmd(Some(&owner))
        .args(["config", "get", "git_protocol"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "ssh")
        .unwrap_or(false);
    Ok(if ssh {
        format!("git@{host}:{owner}/{name}.git")
    } else {
        format!("https://{host}/{owner}/{name}.git")
    })
}

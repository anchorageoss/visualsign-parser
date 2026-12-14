//! Read the release range from local git and PR metadata from GitHub via `gh`.
//! Nothing here is specific to a deployment; everything comes from the repo and its PRs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::chains::{
    APP_CARGO_TOML, APP_CONTAINERFILE, CHAIN_PARSERS_DIR, ChainSurface, PROTO,
    crates_from_dir_listing, parse_chain_features, parse_default_features, parse_proto_chains,
};
use crate::entries::{
    CoAuthor, co_author_trailers, display_line, integrator_note, is_bot, is_breaking,
    pr_number_from_subject, sections_for,
};
use crate::render::{Entry, Release};

pub struct Git<'a> {
    pub dir: &'a Path,
}

impl Git<'_> {
    pub fn run(&self, args: &[&str]) -> Result<String> {
        run(
            Command::new("git").arg("-C").arg(self.dir).args(args),
            "git",
            args,
        )
    }

    /// The newest parser release tag (`v*`) at or before `rev`, skipping others
    /// such as `tvc-deploy-*`.
    pub fn latest_tag(&self, rev: &str) -> Result<String> {
        Ok(self
            .run(&[
                "describe",
                "--tags",
                "--match",
                "v[0-9]*",
                "--abbrev=0",
                rev,
            ])?
            .trim()
            .to_string())
    }

    /// The committer date of `rev` as `YYYY-MM-DD`, so a release's docs date is stable.
    pub fn date(&self, rev: &str) -> Result<String> {
        Ok(self
            .run(&["log", "-1", "--format=%cs", rev])?
            .trim()
            .to_string())
    }

    /// `rev` resolved to a commit SHA; fails when it doesn't name a commit.
    fn commit(&self, rev: &str) -> Result<String> {
        Ok(self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{rev}^{{commit}}"),
            ])
            .with_context(|| format!("{rev} is not a commit"))?
            .trim()
            .to_string())
    }

    /// Whether `path` exists at `commit` (a resolved SHA, so a failure means the path
    /// is absent rather than the ref being bad).
    fn exists(&self, commit: &str, path: &str) -> bool {
        self.run(&["cat-file", "-e", &format!("{commit}:{path}")])
            .is_ok()
    }

    /// File contents at a resolved commit; empty when the file doesn't exist there.
    /// Any other git failure is an error.
    fn file(&self, commit: &str, path: &str) -> Result<String> {
        if !self.exists(commit, path) {
            return Ok(String::new());
        }
        self.run(&["show", &format!("{commit}:{path}")])
    }

    /// The chain surface at `rev`. Paths missing at `rev` read as empty; the caller
    /// decides whether that is acceptable (see [`ChainSurface::check_release`]).
    pub fn chain_surface(&self, rev: &str) -> Result<ChainSurface> {
        let commit = self.commit(rev)?;
        let crates = if self.exists(&commit, CHAIN_PARSERS_DIR) {
            crates_from_dir_listing(&self.run(&[
                "ls-tree",
                "--name-only",
                &format!("{commit}:{CHAIN_PARSERS_DIR}"),
            ])?)
        } else {
            Default::default()
        };
        Ok(ChainSurface {
            crates,
            app_default: parse_default_features(&self.file(&commit, APP_CARGO_TOML)?),
            image_features: parse_chain_features(&self.file(&commit, APP_CONTAINERFILE)?),
            proto: parse_proto_chains(&self.file(&commit, PROTO)?),
        })
    }

    /// First-parent commits in `from..to`, oldest first, as (sha, subject).
    pub fn commits(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        let out = self.run(&[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H%x1f%s",
            &format!("{from}..{to}"),
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| l.split_once('\x1f'))
            .map(|(sha, subject)| (sha.to_string(), subject.to_string()))
            .collect())
    }

    /// Files a first-parent commit changed (works for squash and merge commits).
    pub fn files(&self, sha: &str) -> Result<Vec<String>> {
        let out = self.run(&["diff", "--name-only", &format!("{sha}^"), sha])?;
        Ok(out.lines().map(str::to_string).collect())
    }

    pub fn message(&self, sha: &str) -> Result<String> {
        self.run(&["log", "-1", "--format=%B", sha])
    }
}

#[derive(Debug, Deserialize)]
pub struct PullRequest {
    pub title: String,
    pub url: String,
    pub body: String,
    pub author: Author,
    pub labels: Vec<Label>,
}

#[derive(Debug, Deserialize)]
pub struct Author {
    pub login: String,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Debug, Deserialize)]
pub struct Label {
    pub name: String,
}

pub fn gh_repo(dir: &Path) -> Result<String> {
    let args = [
        "repo",
        "view",
        "--json",
        "nameWithOwner",
        "--jq",
        ".nameWithOwner",
    ];
    Ok(
        run(Command::new("gh").current_dir(dir).args(args), "gh", &args)?
            .trim()
            .to_string(),
    )
}

pub fn gh_pr(repo: &str, number: u64) -> Result<PullRequest> {
    let n = number.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "--repo",
        repo,
        "--json",
        "title,url,body,author,labels",
    ];
    let out = run(Command::new("gh").args(args), "gh", &args)?;
    serde_json::from_str(&out).with_context(|| format!("parse gh output for PR #{number}"))
}

/// Everything the announcement needs for `from..to`.
pub fn collect(git: &Git<'_>, repo: &str, from: &str, to: &str) -> Result<Release> {
    let at = git.chain_surface(to)?;
    // The release being announced must have a readable surface; a missing path there
    // means the layout moved and every chain would read as opt-in.
    at.check_release(to)?;
    // The previous tag may predate the feature lists (tags before v0.700.0 have
    // neither), so its surface is allowed to be partial; see `ChainSurface::was_enabled`.
    let previous = git.chain_surface(from)?;
    let known: BTreeSet<String> = at
        .crates
        .iter()
        .filter(|c| *c != "unspecified")
        .cloned()
        .collect();

    let mut logins = Logins::default();
    let mut entries = Vec::new();
    for (sha, subject) in git.commits(from, to)? {
        let Some(number) = pr_number_from_subject(&subject) else {
            eprintln!(
                "skipping {} (no PR number): {subject}",
                &sha[..sha.len().min(10)]
            );
            continue;
        };
        let pr = gh_pr(repo, number)?;
        let files = git.files(&sha)?;
        let labels: Vec<String> = pr.labels.into_iter().map(|l| l.name).collect();
        let author = if pr.author.is_bot || is_bot(&pr.author.login, "") {
            String::new()
        } else {
            pr.author.login
        };
        entries.push(Entry {
            number,
            url: pr.url,
            line: display_line(&pr.title, &pr.body),
            co_authors: {
                let mut people: Vec<String> = Vec::new();
                for c in co_author_trailers(&git.message(&sha)?) {
                    let who = logins.resolve(repo, &c);
                    if !is_bot(&who, "") && who != author && !people.contains(&who) {
                        people.push(who);
                    }
                }
                people
            },
            author,
            sections: sections_for(&pr.title, &files, &known),
            breaking: is_breaking(&pr.title, &labels, &pr.body),
            integrator_note: integrator_note(&pr.body),
        });
    }

    Ok(Release {
        repo: repo.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        chains: crate::chains::rows(&at, &previous),
        entries,
    })
}

/// Co-author email -> GitHub login, cached per email.
#[derive(Default)]
struct Logins {
    cache: BTreeMap<String, Option<String>>,
}

impl Logins {
    /// The co-author's GitHub login if it can be found, otherwise their name. A
    /// non-noreply email is looked up through the repo's commits by that author.
    fn resolve(&mut self, repo: &str, c: &CoAuthor) -> String {
        if let Some(login) = c.noreply_login() {
            return login;
        }
        if c.email.is_empty() {
            return c.name.clone();
        }
        let key = c.email.to_ascii_lowercase();
        let login = self
            .cache
            .entry(key)
            .or_insert_with(|| gh_login_for_email(repo, &c.email))
            .clone();
        login.unwrap_or_else(|| c.name.clone())
    }
}

fn gh_login_for_email(repo: &str, email: &str) -> Option<String> {
    let email: String = email
        .chars()
        .map(|c| match c {
            '+' => "%2B".to_string(),
            '&' => "%26".to_string(),
            '#' => "%23".to_string(),
            c => c.to_string(),
        })
        .collect();
    let path = format!("repos/{repo}/commits?author={email}&per_page=1");
    let args = ["api", &path, "--jq", ".[0].author.login // empty"];
    let login = run(Command::new("gh").args(args), "gh", &args).ok()?;
    let login = login.trim();
    (!login.is_empty()).then(|| login.to_string())
}

fn run(cmd: &mut Command, program: &str, args: &[&str]) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {program} (is it installed and on PATH?)"))?;
    if !out.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).with_context(|| format!("{program} output is not UTF-8"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A throwaway git repo under the system temp dir, removed on drop.
    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Repo {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "release-notes-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            let repo = Repo(dir);
            repo.git(&["init", "-q"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        }

        fn write(&self, path: &str, contents: &str) {
            let full = self.0.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, contents).unwrap();
        }

        fn commit_and_tag(&self, tag: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "--allow-empty", "-m", tag]);
            self.git(&["tag", tag]);
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_surface(repo: &Repo) {
        repo.write(
            &format!("{CHAIN_PARSERS_DIR}/visualsign-near/Cargo.toml"),
            "",
        );
        repo.write(
            APP_CARGO_TOML,
            "[features]\ndefault = [\"near\"]\nnear = []\n",
        );
        repo.write(APP_CONTAINERFILE, "ARG CHAIN_FEATURES=\"near\"\n");
    }

    #[test]
    fn latest_tag_skips_non_release_tags() {
        let repo = Repo::new("tags");
        repo.commit_and_tag("v1.0.0");
        repo.commit_and_tag("v1.1.0");
        repo.commit_and_tag("tvc-deploy-0123456789ab");
        let git = Git { dir: &repo.0 };

        assert_eq!(git.latest_tag("HEAD").unwrap(), "v1.1.0");
        assert_eq!(git.latest_tag("v1.1.0^").unwrap(), "v1.0.0");
    }

    #[test]
    fn chain_surface_reads_the_layout_at_a_tag() {
        let repo = Repo::new("surface");
        repo.commit_and_tag("v0");
        write_surface(&repo);
        repo.commit_and_tag("v1");
        let git = Git { dir: &repo.0 };

        let at = git.chain_surface("v1").unwrap();
        assert_eq!(at.enabled().into_iter().collect::<Vec<_>>(), ["near"]);
        at.check_release("v1").unwrap();

        // Missing paths at an older tag read as empty rather than failing.
        let before = git.chain_surface("v0").unwrap();
        assert!(before.crates.is_empty() && before.app_default.is_empty());

        assert!(git.chain_surface("no-such-tag").is_err());
    }

    #[test]
    fn collect_fails_when_the_release_surface_is_empty() {
        let repo = Repo::new("moved");
        write_surface(&repo);
        repo.commit_and_tag("v1");
        // The layout moves: the paths the surface is read from no longer exist.
        repo.git(&["rm", "-q", "-r", "src", "images"]);
        repo.write("moved/Cargo.toml", "[features]\ndefault = [\"near\"]\n");
        repo.commit_and_tag("v2");
        let git = Git { dir: &repo.0 };

        // Fails before any PR lookup, so no `gh` is needed.
        let err = collect(&git, "o/r", "v1", "v2").err().unwrap();
        assert!(err.to_string().contains(CHAIN_PARSERS_DIR), "{err}");
    }
}

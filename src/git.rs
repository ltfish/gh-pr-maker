//! Git queries and the push command.

use std::path::Path;

use anyhow::{Result, bail};

use crate::cmd::{self, Tools};

pub fn git(tools: &Tools, dir: &Path, args: &[&str]) -> Result<String> {
    cmd::run(&tools.git, args, Some(dir), None)?.ok(&format!("git {}", args.join(" ")))
}

/// Return the commit a ref points to, or None if the ref does not exist.
pub fn rev_parse(tools: &Tools, dir: &Path, rev: &str) -> Result<Option<String>> {
    let spec = format!("{rev}^{{commit}}");
    let out = cmd::run(&tools.git, &["rev-parse", "--verify", "--quiet", &spec], Some(dir), None)?;
    Ok(out.success.then(|| out.stdout.trim().to_string()))
}

/// Return a list of (remote name, fetch URL).
pub fn remotes(tools: &Tools, dir: &Path) -> Result<Vec<(String, String)>> {
    let out = cmd::run(&tools.git, &["config", "--get-regexp", r"^remote\..*\.url$"], Some(dir), None)?;
    // `git config --get-regexp` exits with 1 when nothing matches
    if !out.success && out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    Ok(out
        .stdout
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_string(), url.trim().to_string()))
        })
        .collect())
}

/// Parse `OWNER/NAME` out of a GitHub remote URL.
pub fn github_slug(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .or_else(|| url.strip_prefix("ssh://"))
            .or_else(|| url.strip_prefix("git://"))?;
        let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
        let host_end = rest.find(['/', ':'])?;
        let (host, path) = rest.split_at(host_end);
        let host = host.split(':').next().unwrap_or(host);
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        let path = path.trim_start_matches(':').trim_start_matches('/');
        // We skip the port number in URLs like ssh://git@github.com:22/owner/name
        match path.split_once('/') {
            Some((port, rest)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => rest,
            _ => path,
        }
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(name), None) if !owner.is_empty() && !name.is_empty() => {
            Some(format!("{owner}/{name}"))
        }
        _ => None,
    }
}

/// Return the default branch of a remote as recorded by the last clone or `git remote set-head`.
pub fn remote_default_branch(tools: &Tools, dir: &Path, remote: &str) -> Result<Option<String>> {
    let head = format!("refs/remotes/{remote}/HEAD");
    let out = cmd::run(&tools.git, &["symbolic-ref", "--quiet", "--short", &head], Some(dir), None)?;
    if !out.success {
        return Ok(None);
    }
    let prefix = format!("{remote}/");
    Ok(out.stdout.trim().strip_prefix(&prefix).map(str::to_string))
}

pub fn merge_base(tools: &Tools, dir: &Path, a: &str, b: &str) -> Result<String> {
    Ok(git(tools, dir, &["merge-base", a, b])?.trim().to_string())
}

/// Return the one-line summaries of the commits in `from..to`, oldest last.
pub fn log_oneline(tools: &Tools, dir: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let range = format!("{from}..{to}");
    let out = git(tools, dir, &["log", "--no-color", "--no-decorate", "--oneline", &range])?;
    Ok(out.lines().map(str::to_string).collect())
}

pub fn diff(tools: &Tools, dir: &Path, from: &str, to: &str) -> Result<String> {
    git(tools, dir, &["diff", "--no-color", "--no-ext-diff", "--stat", "--patch", from, to])
}

/// Return the commit of a branch on a remote, or None if the remote does not have the branch.
pub fn ls_remote_branch(tools: &Tools, dir: &Path, remote: &str, branch: &str) -> Result<Option<String>> {
    let full = format!("refs/heads/{branch}");
    let out = git(tools, dir, &["ls-remote", "--heads", remote, &full])?;
    Ok(out.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name.trim() == full).then(|| sha.trim().to_string())
    }))
}

/// Fetch a branch of a remote into its remote-tracking ref.
pub fn fetch_branch(tools: &Tools, dir: &Path, remote: &str, branch: &str) -> Result<()> {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    git(tools, dir, &["fetch", "--quiet", "--no-tags", remote, &refspec]).map(|_| ())
}

/// Return the number of commits only in `a` and the number of commits only in `b`.
pub fn ahead_behind(tools: &Tools, dir: &Path, a: &str, b: &str) -> Result<(usize, usize)> {
    let range = format!("{a}...{b}");
    let out = git(tools, dir, &["rev-list", "--left-right", "--count", &range])?;
    let mut counts = out.split_whitespace().map(str::parse::<usize>);
    match (counts.next(), counts.next()) {
        (Some(Ok(ahead)), Some(Ok(behind))) => Ok((ahead, behind)),
        _ => bail!("unexpected output of git rev-list: {}", out.trim()),
    }
}

/// The arguments of `git push`. With `expect`, the push is a force push that only succeeds if the
/// remote branch still points to `expect`.
pub fn push_args(remote: &str, branch: &str, remote_branch: &str, expect: Option<&str>) -> Vec<String> {
    let mut args = vec!["push".to_string(), "--porcelain".to_string(), "-u".to_string()];
    if let Some(sha) = expect {
        args.push(format!("--force-with-lease=refs/heads/{remote_branch}:{sha}"));
    }
    args.push(remote.to_string());
    args.push(format!("refs/heads/{branch}:refs/heads/{remote_branch}"));
    args
}

/// Push a local branch to a remote branch, and set the upstream of the local branch.
pub fn push(
    tools: &Tools,
    dir: &Path,
    remote: &str,
    branch: &str,
    remote_branch: &str,
    expect: Option<&str>,
) -> Result<String> {
    let args = push_args(remote, branch, remote_branch, expect);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = cmd::run(&tools.git, &args, Some(dir), None)?;
    if !out.success {
        bail!("git push failed: {}{}", out.stdout.trim(), out.stderr.trim());
    }
    Ok(format!("{}{}", out.stdout, out.stderr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        for (url, want) in [
            ("git@github.com:angr/angr.git", Some("angr/angr")),
            ("git@github.com:angr/angr", Some("angr/angr")),
            ("https://github.com/angr/angr.git", Some("angr/angr")),
            ("https://github.com/angr/angr/", Some("angr/angr")),
            ("https://user@github.com/angr/angr", Some("angr/angr")),
            ("ssh://git@github.com/angr/angr.git", Some("angr/angr")),
            ("ssh://git@github.com:22/angr/angr.git", Some("angr/angr")),
            ("https://gitlab.com/angr/angr.git", None),
            ("/tmp/remote.git", None),
            ("https://github.com/angr", None),
        ] {
            assert_eq!(github_slug(url).as_deref(), want, "{url}");
        }
    }
}

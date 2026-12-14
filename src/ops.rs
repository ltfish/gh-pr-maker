//! Operations on one PR record: resolving defaults, loading the diff, and opening the PR.

use anyhow::{Context, Result, bail};

use crate::cmd::{self, Tools};
use crate::schema::{OpenedPr, PrRecord};
use crate::{gh, git};

/// A PR record with every default filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The target repository, `OWNER/NAME`.
    pub repo: String,
    /// The base branch on the target repository.
    pub base: String,
    /// The local ref we diff against.
    pub base_ref: String,
    pub push_remote: String,
    /// The branch name on the push remote.
    pub remote_branch: String,
    /// The owner of the repository behind the push remote, if it is on GitHub.
    pub head_owner: Option<String>,
    /// The value of `gh pr create --head`.
    pub head: String,
}

pub fn resolve(tools: &Tools, rec: &PrRecord) -> Result<Resolved> {
    let dir = rec.abs_dir.as_path();
    let local_branch = format!("refs/heads/{}", rec.branch);
    if git::rev_parse(tools, dir, &local_branch)?.is_none() {
        bail!("local branch {} does not exist in {}", rec.branch, dir.display());
    }
    let remotes = git::remotes(tools, dir)?;
    let slug_of =
        |name: &str| remotes.iter().find(|(n, _)| n == name).and_then(|(_, url)| git::github_slug(url));
    let push_remote = rec.push_remote().to_string();
    if !remotes.iter().any(|(n, _)| *n == push_remote) {
        bail!("push remote {push_remote} does not exist in {}", dir.display());
    }
    let push_slug = slug_of(&push_remote);

    let repo = match &rec.repo {
        Some(r) => r.clone(),
        None => slug_of("upstream")
            .or_else(|| push_slug.clone())
            .context("cannot derive the target repository from the remotes; set `repo` in the record")?,
    };
    // The remote whose URL points to the target repository holds the base branch
    let base_remote = remotes
        .iter()
        .find(|(_, url)| git::github_slug(url).is_some_and(|s| s.eq_ignore_ascii_case(&repo)))
        .map(|(n, _)| n.clone());

    let base = match &rec.base {
        Some(b) => b.clone(),
        None => {
            let local = match &base_remote {
                Some(r) => git::remote_default_branch(tools, dir, r)?,
                None => None,
            };
            match local {
                Some(b) => b,
                None => gh::default_branch(tools, &repo)
                    .context("cannot find the default branch; set `base` in the record")?,
            }
        }
    };

    let remote_base = base_remote.as_ref().map(|r| format!("refs/remotes/{r}/{base}"));
    let base_ref = match remote_base {
        Some(r) if git::rev_parse(tools, dir, &r)?.is_some() => r,
        _ => {
            let local = format!("refs/heads/{base}");
            if git::rev_parse(tools, dir, &local)?.is_none() {
                bail!("base branch {base} is not available locally; fetch it first");
            }
            local
        }
    };

    let head_owner = push_slug.as_ref().and_then(|s| s.split('/').next()).map(str::to_string);
    let (head, remote_branch) = match &rec.head {
        Some(h) => {
            let branch = h.split_once(':').map_or(h.as_str(), |(_, b)| b);
            (h.clone(), branch.to_string())
        }
        None => {
            let repo_owner = repo.split('/').next().unwrap_or("");
            let head = match &head_owner {
                Some(o) if !o.eq_ignore_ascii_case(repo_owner) => format!("{o}:{}", rec.branch),
                _ => rec.branch.clone(),
            };
            (head, rec.branch.clone())
        }
    };
    let head_owner = match rec.head.as_deref().and_then(|h| h.split_once(':')) {
        Some((owner, _)) => Some(owner.to_string()),
        None => head_owner,
    };

    Ok(Resolved { repo, base, base_ref, push_remote, remote_branch, head_owner, head })
}

#[derive(Debug, Clone)]
pub struct DiffInfo {
    pub resolved: Resolved,
    /// The commits in the PR, newest first.
    pub commits: Vec<String>,
    pub diff: String,
}

pub fn load_diff(tools: &Tools, rec: &PrRecord) -> Result<DiffInfo> {
    let resolved = resolve(tools, rec)?;
    let dir = rec.abs_dir.as_path();
    let head = format!("refs/heads/{}", rec.branch);
    let mb = git::merge_base(tools, dir, &resolved.base_ref, &head)?;
    let commits = git::log_oneline(tools, dir, &mb, &head)?;
    let diff = git::diff(tools, dir, &mb, &head)?;
    Ok(DiffInfo { resolved, commits, diff })
}

#[derive(Debug, Clone, PartialEq)]
pub enum OpenOutcome {
    Created(OpenedPr),
    /// An open PR for the same head already exists, so we link it instead of creating one.
    Linked(OpenedPr),
    DryRun,
}

/// Push the branch and create the PR. `log` receives progress messages.
pub fn open_pr(
    tools: &Tools,
    rec: &PrRecord,
    title: &str,
    body: &str,
    log: &mut dyn FnMut(String),
) -> Result<OpenOutcome> {
    if let Some(pr) = &rec.pr {
        bail!("PR #{} is already open: {}", pr.number, pr.url);
    }
    let title = title.trim();
    if title.is_empty() {
        bail!("the title is empty");
    }
    let r = resolve(tools, rec)?;
    let dir = rec.abs_dir.as_path();
    let head_ref = format!("refs/heads/{}", rec.branch);
    let mb = git::merge_base(tools, dir, &r.base_ref, &head_ref)?;
    let ahead = git::log_oneline(tools, dir, &mb, &head_ref)?.len();
    if ahead == 0 {
        bail!("{} has no commits on top of {}", rec.branch, r.base_ref);
    }

    if let Some(owner) = &r.head_owner {
        match gh::find_prs(tools, &r.repo, &r.remote_branch, owner) {
            Ok(prs) => {
                if let Some(p) = prs.iter().find(|p| p.state == "OPEN") {
                    log(format!("found open PR #{} for {}; linking it", p.number, r.head));
                    return Ok(OpenOutcome::Linked(OpenedPr {
                        number: p.number,
                        url: p.url.clone(),
                        opened_at: None,
                    }));
                }
            }
            Err(e) if tools.dry_run => log(format!("warning: {e:#}")),
            Err(e) => return Err(e),
        }
    }

    let push_args_display = cmd::display(
        &tools.git,
        &["push", "-u", &r.push_remote, &format!("refs/heads/{}:refs/heads/{}", rec.branch, r.remote_branch)],
    );
    let create = gh::CreateArgs {
        repo: &r.repo,
        base: &r.base,
        head: &r.head,
        title,
        body,
        draft: rec.draft,
        labels: &rec.labels,
        reviewers: &rec.reviewers,
        assignees: &rec.assignees,
    };
    let create_display = cmd::display(&tools.gh, &create.to_args());
    if tools.dry_run {
        log(format!("[dry-run] {push_args_display}"));
        log(format!("[dry-run] {create_display} <<< body ({} bytes)", body.len()));
        return Ok(OpenOutcome::DryRun);
    }

    log(format!("$ {push_args_display}"));
    let out = git::push(tools, dir, &r.push_remote, &rec.branch, &r.remote_branch)?;
    for line in out.lines().filter(|l| !l.trim().is_empty()) {
        log(format!("  {line}"));
    }
    log(format!("$ {create_display}"));
    let (number, url) = gh::create_pr(tools, &create)?;
    log(format!("created PR #{number}: {url}"));
    Ok(OpenOutcome::Created(OpenedPr {
        number,
        url,
        opened_at: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
    }))
}

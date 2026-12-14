//! Operations on one PR record: resolving defaults, loading the diff, opening the PR, and pushing the branch.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteState {
    /// The remote branch does not exist.
    NotPushed,
    UpToDate,
    /// The local branch has new commits on top of the remote branch.
    Ahead,
    /// The remote branch has commits that the local branch does not have, so only a force push updates it.
    Differs,
}

/// The local branch of a record compared with its branch on the push remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBranch {
    pub local: String,
    pub remote: Option<String>,
    /// The number of commits only on the local branch.
    pub ahead: usize,
    /// The number of commits only on the remote branch.
    pub behind: usize,
}

impl RemoteBranch {
    pub fn state(&self) -> RemoteState {
        match &self.remote {
            None => RemoteState::NotPushed,
            Some(r) if *r == self.local => RemoteState::UpToDate,
            Some(_) if self.behind == 0 => RemoteState::Ahead,
            Some(_) => RemoteState::Differs,
        }
    }

    /// Whether a push would change the remote branch.
    pub fn needs_push(&self) -> bool {
        matches!(self.state(), RemoteState::Ahead | RemoteState::Differs)
    }
}

pub fn remote_branch(tools: &Tools, rec: &PrRecord, r: &Resolved) -> Result<RemoteBranch> {
    let dir = rec.abs_dir.as_path();
    let local = git::rev_parse(tools, dir, &format!("refs/heads/{}", rec.branch))?
        .with_context(|| format!("local branch {} does not exist", rec.branch))?;
    let remote = git::ls_remote_branch(tools, dir, &r.push_remote, &r.remote_branch)?;
    let (mut ahead, mut behind) = (0, 0);
    if let Some(sha) = remote.as_deref().filter(|sha| *sha != local) {
        // We need the remote commit locally to count the commits on each side
        if git::rev_parse(tools, dir, sha)?.is_none() {
            git::fetch_branch(tools, dir, &r.push_remote, &r.remote_branch)?;
        }
        (ahead, behind) = git::ahead_behind(tools, dir, &local, sha)?;
    }
    Ok(RemoteBranch { local, remote, ahead, behind })
}

#[derive(Debug, Clone)]
pub struct DiffInfo {
    pub resolved: Resolved,
    /// The commits in the PR, newest first.
    pub commits: Vec<String>,
    pub diff: String,
    /// The remote branch, or the error from querying the push remote.
    pub remote: Result<RemoteBranch, String>,
}

pub fn load_diff(tools: &Tools, rec: &PrRecord) -> Result<DiffInfo> {
    let resolved = resolve(tools, rec)?;
    let dir = rec.abs_dir.as_path();
    let head = format!("refs/heads/{}", rec.branch);
    let mb = git::merge_base(tools, dir, &resolved.base_ref, &head)?;
    let commits = git::log_oneline(tools, dir, &mb, &head)?;
    let diff = git::diff(tools, dir, &mb, &head)?;
    let remote = remote_branch(tools, rec, &resolved).map_err(|e| format!("{e:#}"));
    Ok(DiffInfo { resolved, commits, diff, remote })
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

    match remote_branch(tools, rec, &r) {
        Ok(rb) if rb.state() == RemoteState::Differs => bail!(
            "{}/{} differs from the local branch; force push it with `f` first",
            r.push_remote,
            r.remote_branch
        ),
        Ok(_) => {}
        Err(e) if tools.dry_run => log(format!("warning: {e:#}")),
        Err(e) => return Err(e),
    }

    let push_args_display = push_display(tools, rec, &r, None);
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
    let out = git::push(tools, dir, &r.push_remote, &rec.branch, &r.remote_branch, None)?;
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

fn push_display(tools: &Tools, rec: &PrRecord, r: &Resolved, expect: Option<&str>) -> String {
    let args = git::push_args(&r.push_remote, &rec.branch, &r.remote_branch, expect);
    cmd::display(&tools.git, &args.iter().map(String::as_str).collect::<Vec<_>>())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    DryRun,
}

/// Force push the branch of a record. The push only succeeds if the remote branch still points to
/// `expect`, which is the remote commit the user saw.
pub fn force_push(
    tools: &Tools,
    rec: &PrRecord,
    expect: &str,
    log: &mut dyn FnMut(String),
) -> Result<PushOutcome> {
    let r = resolve(tools, rec)?;
    let display = push_display(tools, rec, &r, Some(expect));
    if tools.dry_run {
        log(format!("[dry-run] {display}"));
        return Ok(PushOutcome::DryRun);
    }
    log(format!("$ {display}"));
    let out =
        git::push(tools, rec.abs_dir.as_path(), &r.push_remote, &rec.branch, &r.remote_branch, Some(expect))?;
    for line in out.lines().filter(|l| !l.trim().is_empty()) {
        log(format!("  {line}"));
    }
    Ok(PushOutcome::Pushed)
}

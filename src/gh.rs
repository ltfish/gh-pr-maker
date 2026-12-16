//! GitHub queries and PR creation through the `gh` CLI.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::cmd::{self, Tools};

fn gh(tools: &Tools, args: &[&str], stdin: Option<&str>) -> Result<String> {
    cmd::run(&tools.gh, args, None, stdin)?.ok(&format!("gh {}", args.first().copied().unwrap_or("")))
}

pub fn default_branch(tools: &Tools, repo: &str) -> Result<String> {
    let out = gh(
        tools,
        &["repo", "view", repo, "--json", "defaultBranchRef", "-q", ".defaultBranchRef.name"],
        None,
    )?;
    let name = out.trim();
    if name.is_empty() {
        bail!("gh did not report a default branch for {repo}");
    }
    Ok(name.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListedPr {
    pub number: u64,
    pub url: String,
    pub state: String,
    #[serde(rename = "headRepositoryOwner")]
    pub head_owner: Option<Login>,
    #[serde(default, rename = "mergedAt")]
    pub merged_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Login {
    pub login: String,
}

/// Return the PRs of `repo` whose head is `head_branch` in a repository owned by `head_owner`.
pub fn find_prs(tools: &Tools, repo: &str, head_branch: &str, head_owner: &str) -> Result<Vec<ListedPr>> {
    let out = gh(
        tools,
        &[
            "pr",
            "list",
            "-R",
            repo,
            "--head",
            head_branch,
            "--state",
            "all",
            "--json",
            "number,url,state,headRepositoryOwner,mergedAt",
        ],
        None,
    )?;
    let prs = parse_pr_list(&out)?;
    Ok(prs
        .into_iter()
        .filter(|p| p.head_owner.as_ref().is_none_or(|o| o.login.eq_ignore_ascii_case(head_owner)))
        .collect())
}

pub fn parse_pr_list(json: &str) -> Result<Vec<ListedPr>> {
    serde_json::from_str(json).context("parsing `gh pr list` output")
}

pub struct CreateArgs<'a> {
    pub repo: &'a str,
    pub base: &'a str,
    pub head: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
    pub labels: &'a [String],
    pub reviewers: &'a [String],
    pub assignees: &'a [String],
}

impl CreateArgs<'_> {
    /// The arguments of `gh`. The body goes through stdin.
    pub fn to_args(&self) -> Vec<&str> {
        let mut args = vec![
            "pr",
            "create",
            "-R",
            self.repo,
            "--base",
            self.base,
            "--head",
            self.head,
            "--title",
            self.title,
            "--body-file",
            "-",
        ];
        if self.draft {
            args.push("--draft");
        }
        for (flag, values) in
            [("--label", self.labels), ("--reviewer", self.reviewers), ("--assignee", self.assignees)]
        {
            for v in values {
                args.push(flag);
                args.push(v);
            }
        }
        args
    }
}

/// Create a PR and return its number and URL.
pub fn create_pr(tools: &Tools, args: &CreateArgs) -> Result<(u64, String)> {
    let out = gh(tools, &args.to_args(), Some(args.body))?;
    parse_created_url(&out).with_context(|| format!("unexpected `gh pr create` output: {}", out.trim()))
}

pub fn parse_created_url(out: &str) -> Option<(u64, String)> {
    out.lines().rev().find_map(|line| {
        let url = line.trim();
        let number = pr_number_from_url(url)?;
        Some((number, url.to_string()))
    })
}

pub fn pr_number_from_url(url: &str) -> Option<u64> {
    let (_, rest) = url.rsplit_once("/pull/")?;
    rest.trim_end_matches('/').parse().ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrView {
    pub number: u64,
    pub url: String,
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub review_decision: Option<String>,
    #[serde(default)]
    pub mergeable: Option<String>,
    #[serde(default)]
    pub status_check_rollup: Option<Vec<Check>>,
    #[serde(default)]
    pub merged_at: Option<String>,
}

/// A check run of GitHub Actions and other apps, or a commit status.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    #[serde(rename = "__typename", default)]
    pub typename: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CheckSummary {
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
    pub skipped: usize,
}

impl CheckSummary {
    pub fn total(&self) -> usize {
        self.passed + self.failed + self.pending + self.skipped
    }
}

impl PrView {
    pub fn checks(&self) -> CheckSummary {
        let mut s = CheckSummary::default();
        for c in self.status_check_rollup.iter().flatten() {
            let verdict = if c.typename == "StatusContext" {
                c.state.as_deref().unwrap_or("")
            } else if c.status.as_deref() != Some("COMPLETED") {
                "PENDING"
            } else {
                c.conclusion.as_deref().unwrap_or("")
            };
            match verdict {
                "SUCCESS" | "NEUTRAL" => s.passed += 1,
                "SKIPPED" => s.skipped += 1,
                "PENDING" | "EXPECTED" | "" => s.pending += 1,
                _ => s.failed += 1,
            }
        }
        s
    }
}

/// Query a PR by its URL.
pub fn pr_view(tools: &Tools, url: &str) -> Result<PrView> {
    let out = gh(
        tools,
        &[
            "pr",
            "view",
            url,
            "--json",
            "number,url,state,isDraft,reviewDecision,mergeable,statusCheckRollup,mergedAt",
        ],
        None,
    )?;
    parse_pr_view(&out)
}

pub fn parse_pr_view(json: &str) -> Result<PrView> {
    serde_json::from_str(json).context("parsing `gh pr view` output")
}

pub fn browse(tools: &Tools, url: &str) -> Result<()> {
    gh(tools, &["pr", "view", url, "--web"], None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_url() {
        let out = "Warning: 1 uncommitted change\nhttps://github.com/o/r/pull/42\n";
        assert_eq!(parse_created_url(out), Some((42, "https://github.com/o/r/pull/42".into())));
        assert_eq!(parse_created_url("nothing here"), None);
    }

    #[test]
    fn view_and_checks() {
        let json = r#"{
            "number": 5, "url": "https://github.com/o/r/pull/5", "state": "OPEN", "isDraft": true,
            "reviewDecision": "REVIEW_REQUIRED", "mergeable": "MERGEABLE",
            "statusCheckRollup": [
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS", "name": "a"},
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE", "name": "b"},
                {"__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": "", "name": "c"},
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SKIPPED", "name": "d"},
                {"__typename": "StatusContext", "state": "SUCCESS", "context": "e"},
                {"__typename": "StatusContext", "state": "PENDING", "context": "f"}
            ]
        }"#;
        let v = parse_pr_view(json).unwrap();
        assert!(v.is_draft);
        assert_eq!(v.review_decision.as_deref(), Some("REVIEW_REQUIRED"));
        assert_eq!(v.checks(), CheckSummary { passed: 2, failed: 1, pending: 2, skipped: 1 });

        let minimal =
            parse_pr_view(r#"{"number":1,"url":"u","state":"MERGED","reviewDecision":""}"#).unwrap();
        assert_eq!(minimal.checks().total(), 0);
    }

    #[test]
    fn create_args() {
        let labels = vec!["bug".to_string()];
        let args = CreateArgs {
            repo: "o/r",
            base: "main",
            head: "me:fix",
            title: "T",
            body: "B",
            draft: true,
            labels: &labels,
            reviewers: &[],
            assignees: &[],
        };
        assert_eq!(
            args.to_args().join(" "),
            "pr create -R o/r --base main --head me:fix --title T --body-file - --draft --label bug"
        );
    }

    #[test]
    fn pr_list() {
        let prs =
            parse_pr_list(r#"[{"number":3,"url":"u","state":"OPEN","headRepositoryOwner":{"login":"me"}}]"#)
                .unwrap();
        assert_eq!(prs[0].head_owner.as_ref().unwrap().login, "me");
    }
}

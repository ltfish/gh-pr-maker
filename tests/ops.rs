mod common;

use std::fs;

use common::Fixture;
use gh_pr_maker::cmd::Tools;
use gh_pr_maker::ops::{self, OpenOutcome};

#[test]
fn resolve_and_diff() {
    let fx = Fixture::new();
    let d = ops::load_diff(&fx.tools, &fx.record()).unwrap();
    assert_eq!(d.resolved.repo, "o/r");
    assert_eq!(d.resolved.base, "main");
    assert_eq!(d.resolved.base_ref, "refs/heads/main");
    assert_eq!(d.resolved.head, "me:fix");
    assert_eq!(d.resolved.head_owner.as_deref(), Some("me"));
    assert_eq!(d.commits.len(), 1);
    assert!(d.commits[0].ends_with("Fix a"));
    assert!(d.diff.contains("-old\n+new"));
    // the base branch came from `gh repo view` because the remote is not on GitHub
    assert!(fx.gh_log().contains("repo view o/r"));
}

#[test]
fn resolve_prefers_remote_tracking_base() {
    let fx = Fixture::new();
    common::git(&fx.work, &["fetch", "-q", "origin"]);
    let mut rec = fx.record();
    rec.base = Some("main".into());
    // a GitHub URL for the remote lets us find the remote of the target repository
    common::git(&fx.work, &["config", "remote.origin.url", "git@github.com:o/r.git"]);
    let r = ops::resolve(&fx.tools, &rec).unwrap();
    assert_eq!(r.base_ref, "refs/remotes/origin/main");

    rec.head = None;
    let r = ops::resolve(&fx.tools, &rec).unwrap();
    assert_eq!(r.head, "fix");
    common::git(&fx.work, &["remote", "add", "fork", "https://github.com/me/r.git"]);
    rec.push_remote = Some("fork".into());
    let r = ops::resolve(&fx.tools, &rec).unwrap();
    assert_eq!(r.head, "me:fix");
}

#[test]
fn resolve_errors() {
    let fx = Fixture::new();
    let mut rec = fx.record();
    rec.branch = "missing".into();
    let err = ops::resolve(&fx.tools, &rec).unwrap_err().to_string();
    assert!(err.contains("does not exist"), "{err}");

    let mut rec = fx.record();
    rec.push_remote = Some("nope".into());
    let err = ops::resolve(&fx.tools, &rec).unwrap_err().to_string();
    assert!(err.contains("push remote nope"), "{err}");

    let mut rec = fx.record();
    rec.repo = None;
    let err = format!("{:#}", ops::resolve(&fx.tools, &rec).unwrap_err());
    assert!(err.contains("set `repo`"), "{err}");
}

#[test]
fn open_pushes_and_creates() {
    let fx = Fixture::new();
    let mut log = Vec::new();
    let out =
        ops::open_pr(&fx.tools, &fx.record(), "Edited title", "Edited body\n", &mut |l| log.push(l)).unwrap();
    let OpenOutcome::Created(pr) = out else { panic!("{out:?}") };
    assert_eq!(pr.number, 17);
    assert_eq!(pr.url, "https://github.com/o/r/pull/17");
    assert!(pr.opened_at.is_some());
    assert!(fx.remote_has_fix());
    let gh_log = fx.gh_log();
    assert!(gh_log.contains("pr list -R o/r --head fix --state all"), "{gh_log}");
    assert!(
        gh_log.contains(
            "pr create -R o/r --base main --head me:fix --title Edited title --body-file - --label bug"
        ),
        "{gh_log}"
    );
    assert_eq!(fs::read_to_string(fx.tmp.path().join("body.txt")).unwrap(), "Edited body\n");
    // the local branch tracks the pushed branch
    assert_eq!(common::git(&fx.work, &["rev-parse", "--abbrev-ref", "fix@{upstream}"]).trim(), "origin/fix");
}

#[test]
fn open_links_existing_open_pr() {
    let fx = Fixture::new();
    fs::write(
        fx.tmp.path().join("list.json"),
        r#"[{"number":9,"url":"https://github.com/o/r/pull/9","state":"CLOSED","headRepositoryOwner":{"login":"me"}},
            {"number":11,"url":"https://github.com/o/r/pull/11","state":"OPEN","headRepositoryOwner":{"login":"me"}},
            {"number":12,"url":"https://github.com/o/r/pull/12","state":"OPEN","headRepositoryOwner":{"login":"other"}}]"#,
    )
    .unwrap();
    let out = ops::open_pr(&fx.tools, &fx.record(), "T", "B", &mut |_| {}).unwrap();
    let OpenOutcome::Linked(pr) = out else { panic!("{out:?}") };
    assert_eq!(pr.number, 11);
    assert!(!fx.remote_has_fix());
    assert!(!fx.gh_log().contains("pr create"));
}

#[test]
fn open_dry_run_changes_nothing() {
    let fx = Fixture::new();
    let tools = Tools { dry_run: true, ..fx.tools.clone() };
    let mut log = Vec::new();
    let out = ops::open_pr(&tools, &fx.record(), "T", "B", &mut |l| log.push(l)).unwrap();
    assert_eq!(out, OpenOutcome::DryRun);
    assert!(!fx.remote_has_fix());
    assert!(!fx.gh_log().contains("pr create"));
    assert!(log.iter().any(|l| l.contains("[dry-run]") && l.contains("pr create")), "{log:?}");
}

#[test]
fn open_refuses_bad_records() {
    let fx = Fixture::new();
    let mut rec = fx.record();
    rec.branch = "main".into();
    rec.head = Some("me:main".into());
    let err = ops::open_pr(&fx.tools, &rec, "T", "B", &mut |_| {}).unwrap_err().to_string();
    assert!(err.contains("no commits"), "{err}");

    let err = ops::open_pr(&fx.tools, &fx.record(), "  ", "B", &mut |_| {}).unwrap_err().to_string();
    assert!(err.contains("title is empty"), "{err}");

    let mut rec = fx.record();
    rec.pr = Some(gh_pr_maker::schema::OpenedPr { number: 3, url: "u".into(), opened_at: None });
    let err = ops::open_pr(&fx.tools, &rec, "T", "B", &mut |_| {}).unwrap_err().to_string();
    assert!(err.contains("already open"), "{err}");
    assert!(!fx.remote_has_fix());
}

//! Temporary git repositories and a fake `gh` for tests.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use gh_pr_maker::cmd::Tools;
use gh_pr_maker::schema::{PrFile, PrRecord};
use tempfile::TempDir;

pub struct Fixture {
    pub tmp: TempDir,
    pub work: PathBuf,
    pub remote: PathBuf,
    pub tools: Tools,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// The fake `gh` writes its arguments to `gh.log` and the body of `pr create` to `body.txt`.
/// `pr list` prints `list.json` if it exists. `pr view` reports PR 18 as merged and other PRs as open.
const FAKE_GH: &str = r#"#!/bin/sh
D="$(dirname "$0")"
echo "$*" >> "$D/gh.log"
case "$1 $2" in
  "repo view") echo main ;;
  "pr list") if [ -f "$D/list.json" ]; then cat "$D/list.json"; else echo '[]'; fi ;;
  "pr create") cat > "$D/body.txt"; echo "https://github.com/o/r/pull/17" ;;
  "pr view")
    case "$*" in
      *--web*) ;;
      *pull/18*) echo '{"number":18,"url":"https://github.com/o/r/pull/18","state":"MERGED","isDraft":false,"statusCheckRollup":[],"mergedAt":"2026-12-15T08:12:03Z"}' ;;
      *) echo '{"number":17,"url":"https://github.com/o/r/pull/17","state":"OPEN","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","mergeable":"MERGEABLE","statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}]}' ;;
    esac ;;
  *) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#;

impl Fixture {
    /// A work repository with `main` and a branch `fix` one commit ahead, and a bare remote.
    pub fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote.git");
        let work = tmp.path().join("work");
        fs::create_dir(&work).unwrap();
        git(tmp.path(), &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]);
        git(&work, &["init", "-q", "-b", "main"]);
        fs::write(work.join("a.txt"), "old\n").unwrap();
        git(&work, &["add", "a.txt"]);
        git(&work, &["commit", "-q", "-m", "init"]);
        git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&work, &["push", "-q", "origin", "main"]);
        git(&work, &["checkout", "-q", "-b", "fix"]);
        fs::write(work.join("a.txt"), "new\n").unwrap();
        git(&work, &["commit", "-q", "-am", "Fix a"]);
        git(&work, &["checkout", "-q", "main"]);

        let gh = tmp.path().join("gh");
        fs::write(&gh, FAKE_GH).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = Tools { gh, ..Tools::default() };
        Fixture { tmp, work, remote, tools }
    }

    pub fn record(&self) -> PrRecord {
        PrRecord {
            dir: "work".into(),
            abs_dir: self.work.clone(),
            branch: "fix".into(),
            title: "Fix a".into(),
            body: "Body line 1\nline 2\n".into(),
            repo: Some("o/r".into()),
            head: Some("me:fix".into()),
            labels: vec!["bug".into()],
            ..Default::default()
        }
    }

    /// Write a PR file with one record next to the repositories and return its path.
    pub fn write_file(&self, rec: PrRecord) -> PathBuf {
        self.write_records(vec![rec])
    }

    pub fn write_records(&self, prs: Vec<PrRecord>) -> PathBuf {
        let path = self.tmp.path().join("prs.json");
        let file = PrFile { version: 1, prs, extra: Default::default(), base_dir: Default::default() };
        file.save(&path).unwrap();
        path
    }

    pub fn gh_log(&self) -> String {
        fs::read_to_string(self.tmp.path().join("gh.log")).unwrap_or_default()
    }

    /// The commit of a branch in the work repository or the remote.
    pub fn sha(dir: &Path, rev: &str) -> String {
        git(dir, &["rev-parse", rev]).trim().to_string()
    }

    /// Create a branch off `main` with one commit, and push it if `push` is true.
    pub fn branch(&self, name: &str, push: bool) {
        git(&self.work, &["checkout", "-q", "-b", name, "main"]);
        fs::write(self.work.join(format!("{name}.txt")), "x\n").unwrap();
        git(&self.work, &["add", "."]);
        git(&self.work, &["commit", "-q", "-m", name]);
        git(&self.work, &["checkout", "-q", "main"]);
        if push {
            git(&self.work, &["push", "-q", "origin", name]);
        }
    }

    /// Push `fix` to the remote, then replace the local `fix` with a different commit.
    pub fn diverge(&self) {
        git(&self.work, &["push", "-q", "origin", "fix"]);
        git(&self.work, &["checkout", "-q", "fix"]);
        fs::write(self.work.join("a.txt"), "newer\n").unwrap();
        git(&self.work, &["commit", "-q", "--amend", "-am", "Fix a better"]);
        git(&self.work, &["checkout", "-q", "main"]);
    }

    /// Add a commit to `fix` on the remote from another clone, so the work repository does not have it.
    pub fn push_from_elsewhere(&self) {
        let other = self.tmp.path().join("other");
        git(self.tmp.path(), &["clone", "-q", "-b", "fix", self.remote.to_str().unwrap(), "other"]);
        fs::write(other.join("b.txt"), "b\n").unwrap();
        git(&other, &["add", "b.txt"]);
        git(&other, &["commit", "-q", "-m", "Add b"]);
        git(&other, &["push", "-q", "origin", "fix"]);
    }

    pub fn remote_has_fix(&self) -> bool {
        Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", "refs/heads/fix"])
            .current_dir(&self.remote)
            .output()
            .unwrap()
            .status
            .success()
    }
}

//! The PR list file. See SCHEMA.md for the format.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrFile {
    pub version: u32,
    pub prs: Vec<PrRecord>,
    /// Unknown top-level fields. We write them back unchanged.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    /// The directory that relative `dir` fields are resolved against.
    #[serde(skip)]
    pub base_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PrRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub dir: PathBuf,
    pub branch: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<OpenedPr>,
    /// Unknown record fields. We write them back unchanged.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    /// `dir` resolved against the directory of the JSON file.
    #[serde(skip)]
    pub abs_dir: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenedPr {
    pub number: u64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<String>,
    /// When the PR was merged. We do not fetch the status of merged PRs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
}

impl OpenedPr {
    pub fn is_merged(&self) -> bool {
        self.merged_at.is_some()
    }
}

/// The current time as an RFC 3339 timestamp.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn is_false(b: &bool) -> bool {
    !*b
}

pub const DEFAULT_PUSH_REMOTE: &str = "origin";

impl PrRecord {
    /// A stable key of the record. This is `id` if set, or `<dir>#<branch>` otherwise.
    pub fn key(&self) -> String {
        match &self.id {
            Some(id) => id.clone(),
            None => format!("{}#{}", self.dir.display(), self.branch),
        }
    }

    /// Resolve `dir` and normalize the line breaks of the body.
    pub fn normalize(&mut self, base_dir: &Path) {
        self.abs_dir = base_dir.join(&self.dir);
        self.body = self.body.replace("\r\n", "\n");
    }

    pub fn push_remote(&self) -> &str {
        self.push_remote.as_deref().unwrap_or(DEFAULT_PUSH_REMOTE)
    }
}

impl PrFile {
    pub fn load(path: &Path) -> Result<PrFile> {
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut file: PrFile =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        file.normalize(path.parent().unwrap_or(Path::new(".")));
        Ok(file)
    }

    pub fn normalize(&mut self, base_dir: &Path) {
        self.base_dir = base_dir.to_path_buf();
        for rec in &mut self.prs {
            rec.normalize(base_dir);
        }
    }

    /// Check the file for errors that make it unusable. Returns one message per problem.
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if self.version != SCHEMA_VERSION {
            errors.push(format!("unsupported version {} (expected {SCHEMA_VERSION})", self.version));
        }
        let mut keys = HashSet::new();
        for (i, rec) in self.prs.iter().enumerate() {
            let at = format!("prs[{i}] ({})", rec.key());
            if !keys.insert(rec.key()) {
                errors.push(format!("{at}: duplicate record; set distinct `id`s"));
            }
            if rec.branch.trim().is_empty() {
                errors.push(format!("{at}: `branch` is empty"));
            }
            if rec.title.trim().is_empty() {
                errors.push(format!("{at}: `title` is empty"));
            }
            if rec.title.contains('\n') {
                errors.push(format!("{at}: `title` contains a newline"));
            }
            if !rec.abs_dir.is_dir() {
                errors.push(format!("{at}: `dir` {} is not a directory", rec.abs_dir.display()));
            }
            if let Some(repo) = &rec.repo
                && !is_repo_slug(repo)
            {
                errors.push(format!("{at}: `repo` must look like OWNER/NAME, got {repo:?}"));
            }
        }
        errors
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_file(path, self)
    }
}

/// Write a value to a JSON file atomically.
pub fn write_file(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    let tmp = tmp_path(path);
    {
        let mut f = fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn tmp_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.tmp{}", std::process::id()))
}

pub fn is_repo_slug(s: &str) -> bool {
    let mut parts = s.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_unknown_fields_and_omits_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        let path = dir.path().join("prs.json");
        let input = r#"{
  "version": 1,
  "note": "top-level extra",
  "prs": [
    {
      "dir": "repo",
      "branch": "fix/a",
      "title": "Fix A",
      "body": "Body",
      "jira": "X-1"
    }
  ]
}
"#;
        fs::write(&path, input).unwrap();
        let mut file = PrFile::load(&path).unwrap();
        assert_eq!(file.prs[0].abs_dir, repo_dir);
        assert!(file.validate().is_empty(), "{:?}", file.validate());
        assert_eq!(file.prs[0].extra["jira"], "X-1");
        file.save(&path).unwrap();
        let out = fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["note"], "top-level extra");
        assert_eq!(v["prs"][0]["jira"], "X-1");
        assert_eq!(v["prs"][0]["dir"], "repo");
        assert!(v["prs"][0].get("approved").is_none());
        assert!(v["prs"][0].get("labels").is_none());

        file.prs[0].approved = true;
        file.prs[0].pr = Some(OpenedPr { number: 7, url: "u".into(), ..Default::default() });
        file.save(&path).unwrap();
        let again = PrFile::load(&path).unwrap();
        assert!(again.prs[0].approved);
        assert_eq!(again.prs[0].pr.as_ref().unwrap().number, 7);
    }

    #[test]
    fn validate_reports_problems() {
        let mut file = PrFile {
            version: 2,
            prs: vec![
                PrRecord {
                    dir: "/nonexistent-dir".into(),
                    branch: "b".into(),
                    title: "".into(),
                    repo: Some("bad".into()),
                    ..Default::default()
                },
                PrRecord {
                    dir: "/nonexistent-dir".into(),
                    branch: "b".into(),
                    title: "t".into(),
                    ..Default::default()
                },
            ],
            extra: Map::new(),
            base_dir: PathBuf::new(),
        };
        file.normalize(Path::new("/"));
        let errors = file.validate().join("\n");
        assert!(errors.contains("unsupported version"));
        assert!(errors.contains("duplicate record"));
        assert!(errors.contains("`title` is empty"));
        assert!(errors.contains("not a directory"));
        assert!(errors.contains("OWNER/NAME"));
    }

    #[test]
    fn repo_slug() {
        assert!(is_repo_slug("angr/angr"));
        assert!(!is_repo_slug("angr"));
        assert!(!is_repo_slug("a/b/c"));
        assert!(!is_repo_slug("/b"));
    }
}

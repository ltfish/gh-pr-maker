//! Merging the edits made in the program with the edits that other processes make to the PR list file.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::schema::{OpenedPr, PrFile, PrRecord, SCHEMA_VERSION, write_file};

/// A record field that the program can change. We read the other fields, but never write them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Body,
    Approved,
    Pr,
}

impl Field {
    pub const ALL: [Field; 4] = [Field::Title, Field::Body, Field::Approved, Field::Pr];

    pub fn name(self) -> &'static str {
        match self {
            Field::Title => "title",
            Field::Body => "body",
            Field::Approved => "approved",
            Field::Pr => "pr",
        }
    }

    fn same(self, a: &PrRecord, b: &PrRecord) -> bool {
        match self {
            Field::Title => a.title == b.title,
            Field::Body => a.body == b.body,
            Field::Approved => a.approved == b.approved,
            Field::Pr => a.pr == b.pr,
        }
    }

    pub fn copy(self, from: &PrRecord, to: &mut PrRecord) {
        match self {
            Field::Title => to.title.clone_from(&from.title),
            Field::Body => to.body.clone_from(&from.body),
            Field::Approved => to.approved = from.approved,
            Field::Pr => to.pr.clone_from(&from.pr),
        }
    }

    /// The value of the field as text for the user.
    pub fn text(self, rec: &PrRecord) -> String {
        match self {
            Field::Title => rec.title.clone(),
            Field::Body => rec.body.clone(),
            Field::Approved => rec.approved.to_string(),
            Field::Pr => rec.pr.as_ref().map_or("no PR".into(), |pr| format!("PR #{} {}", pr.number, pr.url)),
        }
    }
}

/// A field that both the user and another process changed.
#[derive(Debug, Clone)]
pub struct Conflict {
    pub idx: usize,
    pub field: Field,
    /// The record in the file.
    pub theirs: PrRecord,
}

/// The result of merging one record.
#[derive(Debug)]
pub struct Merged {
    /// The record to show and use from now on.
    pub mine: PrRecord,
    /// The values in the file that later changes are compared against.
    pub seen: PrRecord,
    /// The fields of `mine` to write to the file.
    pub writes: Vec<Field>,
    pub conflicts: Vec<Field>,
    /// Whether we left out a new value from the file because of `hold`.
    pub held: bool,
}

/// Merge the record in the program with the same record in the file.
///
/// `seen` is the record in the file when we last merged it, so a field that differs from `seen` has changed.
/// We always write a changed `pr`, and only write the other changed fields when `write_edits` is set.
/// `hold` is the field that the user is typing in. We do not replace its value.
pub fn merge_record(
    mine: &PrRecord,
    seen: &PrRecord,
    theirs: &PrRecord,
    write_edits: bool,
    hold: Option<Field>,
) -> Merged {
    let mut out = Merged {
        mine: theirs.clone(),
        seen: theirs.clone(),
        writes: Vec::new(),
        conflicts: Vec::new(),
        held: false,
    };
    for f in Field::ALL {
        if f.same(mine, theirs) {
            continue;
        }
        let edited = !f.same(mine, seen);
        if !edited && hold != Some(f) {
            continue;
        }
        if f == Field::Pr && !f.same(seen, theirs) {
            if let Some(pr) = combine_prs(mine.pr.as_ref(), theirs.pr.as_ref()) {
                if theirs.pr.as_ref() != Some(&pr) {
                    out.writes.push(f);
                }
                out.mine.pr = Some(pr.clone());
                out.seen.pr = Some(pr);
                continue;
            }
            // Our change is only a merge time for a PR that the record no longer links to
            if seen.pr.is_some() {
                continue;
            }
        }
        f.copy(mine, &mut out.mine);
        if !edited {
            f.copy(seen, &mut out.seen);
            out.held = true;
        } else if !f.same(seen, theirs) {
            f.copy(seen, &mut out.seen);
            out.conflicts.push(f);
        } else if write_edits || f == Field::Pr {
            f.copy(mine, &mut out.seen);
            out.writes.push(f);
        }
    }
    out
}

/// Combine the fields of two links to the same PR.
fn combine_prs(mine: Option<&OpenedPr>, theirs: Option<&OpenedPr>) -> Option<OpenedPr> {
    let (mine, theirs) = (mine?, theirs?);
    (mine.number == theirs.number).then(|| OpenedPr {
        number: theirs.number,
        url: theirs.url.clone(),
        opened_at: theirs.opened_at.clone().or_else(|| mine.opened_at.clone()),
        merged_at: theirs.merged_at.clone().or_else(|| mine.merged_at.clone()),
    })
}

/// The JSON of a PR list file. Unlike `PrFile`, it keeps every value that we do not change.
pub struct Document(Map<String, Value>);

impl Document {
    /// Read the file. Returns None if the file does not exist.
    pub fn load(path: &Path) -> Result<Option<Document>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let root: Map<String, Value> =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if root.get("version") != Some(&json!(SCHEMA_VERSION)) {
            bail!("{} does not have version {SCHEMA_VERSION}", path.display());
        }
        if !root.get("prs").is_some_and(Value::is_array) {
            bail!("{} does not have a list of `prs`", path.display());
        }
        Ok(Some(Document(root)))
    }

    pub fn from_file(file: &PrFile) -> Result<Document> {
        match serde_json::to_value(file)? {
            Value::Object(root) => Ok(Document(root)),
            _ => bail!("the PR list is not an object"),
        }
    }

    pub fn records(&self) -> &[Value] {
        self.0.get("prs").and_then(Value::as_array).map_or(&[], Vec::as_slice)
    }

    /// The position of a record, or the reason why we cannot tell the position.
    pub fn find(&self, rec: &PrRecord) -> Result<usize, String> {
        let text = |v: &Value, name: &str| v.get(name).and_then(Value::as_str).map(str::to_string);
        let same_id = |v: &Value| text(v, "id") == rec.id;
        let same_branch = |v: &Value| {
            text(v, "branch").as_ref() == Some(&rec.branch)
                && text(v, "dir").is_some_and(|dir| Path::new(&dir) == rec.dir)
        };
        let positions = |pred: &dyn Fn(&Value) -> bool| -> Vec<usize> {
            self.records().iter().enumerate().filter(|(_, v)| pred(v)).map(|(i, _)| i).collect()
        };
        let mut found = positions(&|v| same_id(v) && (rec.id.is_some() || same_branch(v)));
        if found.is_empty() {
            // Another process may have added or removed the `id`
            found = positions(&|v| same_branch(v) && (rec.id.is_none() || text(v, "id").is_none()));
        }
        match found[..] {
            [pos] => Ok(pos),
            [] => Err("the record is no longer in the JSON file".into()),
            _ => Err("several records in the JSON file match".into()),
        }
    }

    /// The record at a position, or the reason why the record is not valid.
    pub fn record(&self, pos: usize, base_dir: &Path) -> Result<PrRecord, String> {
        let mut rec: PrRecord = serde_json::from_value(self.records()[pos].clone())
            .map_err(|e| format!("the record in the JSON file is not valid: {e}"))?;
        if rec.title.contains('\n') {
            return Err("the title in the JSON file contains a newline".into());
        }
        rec.normalize(base_dir);
        Ok(rec)
    }

    /// Set a field of the record at a position to its value in `rec`.
    pub fn set(&mut self, pos: usize, field: Field, rec: &PrRecord) -> Result<()> {
        let target = self
            .0
            .get_mut("prs")
            .and_then(|prs| prs.get_mut(pos))
            .and_then(Value::as_object_mut)
            .context("the record is not an object")?;
        let value = match field {
            Field::Title => json!(rec.title),
            Field::Body => json!(rec.body),
            Field::Approved => json!(rec.approved),
            Field::Pr => {
                let mut value = serde_json::to_value(&rec.pr)?;
                // Keep the unknown fields of `pr`
                if let (Some(old), Some(new)) =
                    (target.get("pr").and_then(Value::as_object), value.as_object_mut())
                {
                    let mut all = old.clone();
                    all.append(new);
                    *new = all;
                }
                value
            }
        };
        target.insert(field.name().into(), value);
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_file(path, &self.0)
    }
}

/// The modification time and size of the file, which tell us whether the file changed.
pub type Stamp = (SystemTime, u64);

pub fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(title: &str, body: &str) -> PrRecord {
        PrRecord {
            dir: "d".into(),
            branch: "b".into(),
            title: title.into(),
            body: body.into(),
            ..Default::default()
        }
    }

    fn pr(number: u64, merged_at: Option<&str>) -> Option<OpenedPr> {
        Some(OpenedPr {
            number,
            url: format!("u/{number}"),
            merged_at: merged_at.map(Into::into),
            ..Default::default()
        })
    }

    #[test]
    fn merge_text_fields() {
        // the user changed the title, and another process changed the body and the labels
        let theirs = PrRecord { labels: vec!["x".into()], ..rec("t", "b2") };
        let m = merge_record(&rec("t2", "b"), &rec("t", "b"), &theirs, true, None);
        assert_eq!(m.mine, PrRecord { title: "t2".into(), ..theirs.clone() });
        assert_eq!((m.seen, m.writes, m.conflicts), (m.mine, vec![Field::Title], vec![]));

        // without `write_edits`, the title stays an unsaved edit
        let m = merge_record(&rec("t2", "b"), &rec("t", "b"), &theirs, false, None);
        assert_eq!((m.mine.title.as_str(), m.seen.title.as_str()), ("t2", "t"));
        assert!(m.writes.is_empty() && m.conflicts.is_empty());

        // both changed the title
        let m = merge_record(&rec("t2", "b"), &rec("t", "b"), &rec("t3", "b"), true, None);
        assert_eq!((m.mine.title.as_str(), m.seen.title.as_str()), ("t2", "t"));
        assert_eq!((m.writes, m.conflicts), (vec![], vec![Field::Title]));

        // both made the same change
        let m = merge_record(&rec("t2", "b"), &rec("t", "b"), &rec("t2", "b"), true, None);
        assert_eq!((m.seen.title.as_str(), m.writes, m.conflicts), ("t2", vec![], vec![]));

        // the user is typing in the body
        let m = merge_record(&rec("t", "b"), &rec("t", "b"), &rec("t3", "b2"), true, Some(Field::Body));
        assert_eq!((m.mine.title.as_str(), m.mine.body.as_str(), m.seen.body.as_str()), ("t3", "b", "b"));
        assert!(m.held && m.writes.is_empty());
    }

    #[test]
    fn merge_prs() {
        let with = |pr: Option<OpenedPr>| PrRecord { pr, ..rec("t", "b") };
        let merge = |mine, seen, theirs| merge_record(&with(mine), &with(seen), &with(theirs), false, None);
        // we write `pr` without `write_edits`
        let m = merge(pr(1, None), None, None);
        assert_eq!((m.seen.pr, m.writes), (pr(1, None), vec![Field::Pr]));
        // both linked the same PR
        let m = merge(pr(1, Some("now")), None, pr(1, None));
        assert_eq!((m.mine.pr, m.writes), (pr(1, Some("now")), vec![Field::Pr]));
        // another process linked another PR while we marked the old PR as merged
        let m = merge(pr(1, Some("now")), pr(1, None), pr(2, None));
        assert_eq!((m.mine.pr, m.writes, m.conflicts), (pr(2, None), vec![], vec![]));
        // both linked different PRs
        let m = merge(pr(1, None), None, pr(2, None));
        assert_eq!((m.mine.pr, m.seen.pr, m.conflicts), (pr(1, None), None, vec![Field::Pr]));
    }

    #[test]
    fn document_keeps_other_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prs.json");
        assert!(Document::load(&path).unwrap().is_none());
        let text = r#"{"note": 1, "version": 1, "prs": [
            {"id": "x", "dir": "d", "branch": "b", "title": "other", "labels": []},
            {"jira": "X-1", "approved": false, "dir": "d", "branch": "b", "title": "t", "pr": {"by": "me"}}
        ]}"#;
        fs::write(&path, text).unwrap();
        let mut doc = Document::load(&path).unwrap().unwrap();
        let mut mine = rec("t2", "");
        assert_eq!(doc.find(&mine), Ok(1));
        assert!(doc.record(1, dir.path()).unwrap_err().contains("not valid"));
        mine.pr = pr(7, None);
        doc.set(1, Field::Title, &mine).unwrap();
        doc.set(1, Field::Pr, &mine).unwrap();
        doc.save(&path).unwrap();
        let mut want: Value = serde_json::from_str(text).unwrap();
        want["prs"][1]["title"] = json!("t2");
        want["prs"][1]["pr"] = json!({"by": "me", "number": 7, "url": "u/7"});
        // compare the text to check the order of the fields
        let want = serde_json::to_string_pretty(&want).unwrap() + "\n";
        assert_eq!(fs::read_to_string(&path).unwrap(), want);

        // the `id` identifies a record even if its branch changed
        let id =
            |id: &str, branch: &str| PrRecord { id: Some(id.into()), branch: branch.into(), ..rec("t", "") };
        assert_eq!(doc.find(&id("x", "old")), Ok(0));
        assert_eq!(doc.find(&id("removed-id", "b")), Ok(1));
        assert!(doc.find(&id("y", "z")).unwrap_err().contains("no longer"));

        for bad in ["", "{", "[]", r#"{"version": 2, "prs": []}"#, r#"{"version": 1}"#] {
            fs::write(&path, bad).unwrap();
            assert!(Document::load(&path).is_err(), "{bad}");
        }
    }
}

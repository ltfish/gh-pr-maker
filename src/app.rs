//! Application state and input handling.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use edtui::actions::{DeleteChar, InsertChar, LineBreak, ReplaceChar};
use edtui::clipboard::{Clipboard, InternalClipboard};
use edtui::events::{KeyEventRegister, KeyInput};
use edtui::{EditorEventHandler, EditorMode, EditorState, Lines};

use crate::cmd::Tools;
use crate::diff::{DiffView, Match};
use crate::gh::{ListedPr, PrView};
use crate::ops::{DiffInfo, OpenOutcome, PushOutcome, RemoteBranch, RemoteState};
use crate::schema::{OpenedPr, PrFile, PrRecord};
use crate::sync::{Conflict, Document, Field, Stamp, merge_record, stamp};
use crate::worker::{Job, Msg, Pool};

pub const STATUS_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const FILE_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const WORKER_THREADS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    List,
    Diff,
    Title,
    Body,
}

impl Focus {
    fn next(self) -> Focus {
        match self {
            Focus::List => Focus::Diff,
            Focus::Diff => Focus::Title,
            Focus::Title => Focus::Body,
            Focus::Body => Focus::List,
        }
    }

    fn prev(self) -> Focus {
        match self {
            Focus::List => Focus::Body,
            Focus::Diff => Focus::List,
            Focus::Title => Focus::Diff,
            Focus::Body => Focus::Title,
        }
    }

    pub fn is_editor(self) -> bool {
        matches!(self, Focus::Title | Focus::Body)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Opening,
    Pushing,
}

/// A queued action that changes GitHub or a remote.
enum Action {
    Open(usize),
    /// Force push the branch of a record, replacing the given remote commit.
    Push(usize, String),
}

pub enum DiffSlot {
    Loading,
    Ready(Box<DiffInfo>, DiffView),
    Failed(String),
}

/// The matches of the searched text in one diff.
#[derive(Default)]
pub struct Found {
    /// The text that `matches` belong to.
    text: String,
    pub matches: Vec<Match>,
    /// The index of the current match. None before the user moves to a match in this diff.
    pub current: Option<usize>,
}

/// The state to restore when the user cancels a search.
struct FindInput {
    text: String,
    scroll: usize,
}

/// What a key typed in replace mode changed.
enum Replaced {
    Char(char),
    /// The key added a character at the end of a line.
    Added,
    LineBreak,
}

/// The UI state of one PR record.
pub struct Entry {
    pub title: EditorState,
    pub body: EditorState,
    pub diff: DiffSlot,
    pub diff_scroll: usize,
    pub found: Found,
    pub status: Option<PrView>,
    pub status_err: Option<String>,
    pub status_loading: bool,
    /// A PR on GitHub with the same head that the record does not link to yet.
    pub existing: Option<ListedPr>,
    pub existing_err: Option<String>,
    pub busy: Option<Busy>,
}

/// The filter of the PR list. A PR is shown if it has one of the checked kinds, and if its title or branch
/// contains `text`.
/// `other` covers the PRs that do not have any other kind, so checking every kind shows every PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub merged: bool,
    pub opened: bool,
    pub unpushed: bool,
    pub local_diffs: bool,
    pub other: bool,
    pub text: String,
}

impl Default for Filter {
    fn default() -> Self {
        Filter {
            merged: true,
            opened: true,
            unpushed: true,
            local_diffs: true,
            other: true,
            text: String::new(),
        }
    }
}

impl Filter {
    pub fn is_active(&self) -> bool {
        !self.all_kinds() || !self.text.is_empty()
    }

    fn all_kinds(&self) -> bool {
        self.merged && self.opened && self.unpushed && self.local_diffs && self.other
    }

    /// A short summary, such as `opened, "loop"`.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.all_kinds() {
            let kinds: Vec<&str> = [
                (self.merged, "merged"),
                (self.opened, "opened"),
                (self.unpushed, "unpushed"),
                (self.local_diffs, "pushed with local diffs"),
                (self.other, "other"),
            ]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, name)| name)
            .collect();
            parts.push(if kinds.is_empty() { "no kinds".to_string() } else { kinds.join(", ") });
        }
        if !self.text.is_empty() {
            parts.push(format!("{:?}", self.text));
        }
        parts.join(", ")
    }
}

/// The items of the filter dialog, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterItem {
    Merged,
    Opened,
    Unpushed,
    LocalDiffs,
    Other,
    Text,
    Clear,
}

impl FilterItem {
    pub const ALL: [FilterItem; 7] = [
        FilterItem::Merged,
        FilterItem::Opened,
        FilterItem::Unpushed,
        FilterItem::LocalDiffs,
        FilterItem::Other,
        FilterItem::Text,
        FilterItem::Clear,
    ];

    fn step(self, forward: bool) -> FilterItem {
        let n = Self::ALL.len();
        let i = Self::ALL.iter().position(|&it| it == self).unwrap_or(0);
        Self::ALL[if forward { (i + 1) % n } else { (i + n - 1) % n }]
    }
}

pub enum Popup {
    ConfirmOpen(Vec<usize>),
    /// The records to force push, each with the remote commit that the push replaces.
    ConfirmPush(Vec<(usize, String)>),
    Quit,
    /// The fields that both the user and another process changed. The user decides about them one by one.
    Conflicts {
        conflicts: Vec<Conflict>,
        pos: usize,
        /// Whether the user kept their value of any field, which we then save.
        kept: bool,
    },
    Log {
        scroll: usize,
    },
    Help {
        scroll: usize,
    },
    Filter {
        item: FilterItem,
    },
}

/// The result of merging with the JSON file.
#[derive(Default)]
struct SyncReport {
    written: bool,
    /// The number of records that changed because of the file.
    loaded: usize,
    conflicts: Vec<Conflict>,
    /// The records that we could not merge, each with the reason.
    skipped: Vec<(usize, String)>,
    /// The number of records in the file that the list does not show.
    unlisted: usize,
}

pub struct App {
    pub path: PathBuf,
    pub file: PrFile,
    /// The values in the JSON file that we last merged. Fields with other values in `file` are unsaved edits.
    saved: PrFile,
    /// The stamp of the JSON file when we last merged it. None if we need to merge the file again.
    file_stamp: Option<Stamp>,
    last_file_check: Instant,
    /// How many times in a row we failed to read the JSON file.
    file_errors: usize,
    /// The skipped records and the number of unlisted records that we last told the user about.
    reported: (Vec<(usize, String)>, usize),
    pub tools: Tools,
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub focus: Focus,
    pub popup: Option<Popup>,
    /// The text after `:` while the user types a command.
    pub cmdline: Option<String>,
    pub message: Option<(String, bool)>,
    pub log: Vec<String>,
    pub quit: bool,
    /// The height of the diff text area in the last frame.
    pub diff_height: usize,
    /// The number of PRs that fit in the list in the last frame.
    pub list_page: usize,
    /// The position of the first PR on the screen among the shown PRs.
    pub list_offset: usize,
    pub show_diff: bool,
    /// The searched text in the diffs of every PR. Empty when no search is active.
    pub find: String,
    /// Set while the user types the searched text.
    find_input: Option<FindInput>,
    pub filter: Filter,
    /// Whether no PR is selected because no PR matches the filter.
    no_selection: bool,
    editor_events: EditorEventHandler,
    /// One clipboard shared by every editor.
    clipboard: Clipboard,
    pending_ctrl_w: bool,
    /// Whether `r` waits for the new character.
    pending_replace: bool,
    /// The changes that Backspace reverts in replace mode. None when no editor is in replace mode.
    /// edtui does not have a replace mode, so the editor is in insert mode while we handle the typed keys.
    replacing: Option<Vec<Replaced>>,
    pending_bracket: Option<char>,
    queue: VecDeque<Action>,
    /// Whether an action from `queue` is running.
    running: bool,
    pool: Pool,
    rx: Receiver<Msg>,
    last_refresh: Instant,
}

fn new_editor(text: &str, single_line: bool, clipboard: &Clipboard) -> EditorState {
    let mut state = EditorState::new(Lines::from(text));
    state.set_single_line(single_line);
    state.set_clipboard(clipboard.clone());
    state
}

/// Replace an editor with a new one that shows `text`, and keep the cursor position where possible.
fn replace_editor(state: &mut EditorState, text: &str, single_line: bool, clipboard: &Clipboard) {
    let mut cursor = state.cursor;
    *state = new_editor(text, single_line, clipboard);
    cursor.row = cursor.row.min(state.lines.len().saturating_sub(1));
    cursor.col = cursor.col.min(state.lines.len_col(cursor.row).unwrap_or(0).saturating_sub(1));
    state.cursor = cursor;
}

pub fn editor_text(state: &EditorState) -> String {
    state.lines.to_string()
}

impl App {
    pub fn new(path: PathBuf, file: PrFile, tools: Tools) -> App {
        let (tx, rx) = channel();
        let pool = Pool::new(tools.clone(), WORKER_THREADS, tx);
        let clipboard = Clipboard::new(InternalClipboard::default());
        let entries = file
            .prs
            .iter()
            .map(|rec| Entry {
                title: new_editor(&rec.title, true, &clipboard),
                body: new_editor(&rec.body, false, &clipboard),
                diff: DiffSlot::Loading,
                diff_scroll: 0,
                found: Found::default(),
                status: None,
                status_err: None,
                status_loading: false,
                existing: None,
                existing_err: None,
                busy: None,
            })
            .collect();
        let mut app = App {
            path,
            saved: file.clone(),
            file_stamp: None,
            last_file_check: Instant::now(),
            file_errors: 0,
            reported: Default::default(),
            file,
            tools,
            entries,
            selected: 0,
            focus: Focus::List,
            popup: None,
            cmdline: None,
            message: None,
            log: Vec::new(),
            quit: false,
            diff_height: 20,
            list_page: 10,
            list_offset: 0,
            show_diff: true,
            find: String::new(),
            find_input: None,
            filter: Filter::default(),
            no_selection: false,
            editor_events: EditorEventHandler::default(),
            clipboard,
            pending_ctrl_w: false,
            pending_replace: false,
            replacing: None,
            pending_bracket: None,
            queue: VecDeque::new(),
            running: false,
            pool,
            rx,
            last_refresh: Instant::now(),
        };
        if app.tools.dry_run {
            app.info("dry run: branches are not pushed and PRs are not created");
        }
        for idx in 0..app.entries.len() {
            app.load(idx);
            app.refresh_status(idx);
        }
        app
    }

    pub fn record(&self, idx: usize) -> &PrRecord {
        &self.file.prs[idx]
    }

    fn info(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.log.push(msg.clone());
        self.message = Some((msg, false));
    }

    fn error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.log.push(format!("error: {msg}"));
        self.message = Some((msg, true));
    }

    fn load(&mut self, idx: usize) {
        self.entries[idx].diff = DiffSlot::Loading;
        self.entries[idx].found = Found::default();
        self.pool.submit(Job::Load { idx, rec: self.file.prs[idx].clone() });
    }

    /// The URL of the PR of a record, or of an existing PR with the same head.
    pub fn pr_url(&self, idx: usize) -> Option<&str> {
        match (&self.file.prs[idx].pr, &self.entries[idx].existing) {
            (Some(pr), _) => Some(&pr.url),
            (None, Some(e)) => Some(&e.url),
            (None, None) => None,
        }
    }

    fn refresh_status(&mut self, idx: usize) {
        if self.is_merged(idx) {
            return;
        }
        let Some(url) = self.pr_url(idx).map(str::to_string) else { return };
        if self.entries[idx].status_loading {
            return;
        }
        self.entries[idx].status_loading = true;
        self.pool.submit(Job::Status { idx, url });
    }

    /// Whether the record links to a PR that is marked as merged.
    pub fn is_merged(&self, idx: usize) -> bool {
        self.file.prs[idx].pr.as_ref().is_some_and(OpenedPr::is_merged)
    }

    /// Mark the PR of a record as merged, and link the PR first if the record does not have one.
    fn mark_merged(&mut self, idx: usize, number: u64, url: String, merged_at: Option<String>) {
        let merged_at = Some(merged_at.filter(|t| !t.is_empty()).unwrap_or_else(crate::schema::now));
        let pr = match &self.file.prs[idx].pr {
            Some(pr) => OpenedPr { merged_at, ..pr.clone() },
            None => OpenedPr { number, url, opened_at: None, merged_at },
        };
        let number = pr.number;
        self.entries[idx].existing = None;
        if self.write_pr(idx, pr) {
            self.info(format!("{}: PR #{number} is merged", self.file.prs[idx].key()));
        }
    }

    /// Write the `pr` field of a record to the file. Other unsaved edits stay unsaved.
    fn write_pr(&mut self, idx: usize, pr: OpenedPr) -> bool {
        let what = format!("{}: PR #{} is not saved", self.file.prs[idx].key(), pr.number);
        self.file.prs[idx].pr = Some(pr);
        match self.sync(false) {
            Ok(_) if self.saved.prs[idx].pr == self.file.prs[idx].pr => true,
            Ok(report) => {
                let why = report.skipped.into_iter().find(|(i, _)| *i == idx).map(|(_, why)| why);
                self.error(format!("{what}: {}", why.unwrap_or("the JSON file links another PR".into())));
                false
            }
            Err(e) => {
                self.error(format!("{what}: {e:#}"));
                false
            }
        }
    }

    /// Copy the editor contents into the records.
    fn sync_editors(&mut self) {
        for (rec, e) in self.file.prs.iter_mut().zip(&self.entries) {
            let title = editor_text(&e.title);
            if rec.title != title {
                rec.title = title;
            }
            let body = editor_text(&e.body);
            if rec.body != body {
                rec.body = body;
            }
        }
    }

    pub fn is_dirty(&self) -> bool {
        (0..self.entries.len()).any(|idx| self.is_record_dirty(idx))
    }

    fn is_record_dirty(&self, idx: usize) -> bool {
        let (rec, saved) = (&self.file.prs[idx], &self.saved.prs[idx]);
        rec.approved != saved.approved || rec.pr != saved.pr || self.is_edited(idx)
    }

    /// Whether the title or body of a record differs from the saved file.
    pub fn is_edited(&self, idx: usize) -> bool {
        let saved = &self.saved.prs[idx];
        let e = &self.entries[idx];
        editor_text(&e.title) != saved.title || editor_text(&e.body) != saved.body
    }

    /// Merge with the JSON file, and write the changed `pr` fields. Write the edits of the user as well if
    /// `write_edits` is set.
    fn sync(&mut self, write_edits: bool) -> Result<SyncReport> {
        self.sync_editors();
        self.file_stamp = None;
        let new_stamp = stamp(&self.path);
        let has_new_pr = self.file.prs.iter().zip(&self.saved.prs).any(|(rec, saved)| rec.pr != saved.pr);
        let mut report = SyncReport::default();
        let mut doc = match Document::load(&self.path)? {
            Some(doc) => doc,
            None if write_edits || has_new_pr => {
                report.written = true;
                Document::from_file(&self.saved)?
            }
            None => bail!("{} does not exist", self.path.display()),
        };

        let typing = self.focused_editor().is_some_and(|s| s.mode != EditorMode::Normal);
        let typing_in = match self.focus {
            Focus::Title if typing => Some(Field::Title),
            Focus::Body if typing => Some(Field::Body),
            _ => None,
        };
        let mut merged = Vec::new();
        report.unlisted = doc.records().len();
        for idx in 0..self.entries.len() {
            let seen = &self.saved.prs[idx];
            let pos = doc.find(seen);
            if pos.is_ok() {
                report.unlisted = report.unlisted.saturating_sub(1);
            }
            let theirs = pos.and_then(|pos| Ok((pos, doc.record(pos, &self.file.base_dir)?)));
            let (pos, theirs) = match theirs {
                Ok(found) => found,
                Err(why) => {
                    report.skipped.push((idx, why));
                    continue;
                }
            };
            let hold = typing_in.filter(|_| idx == self.selected);
            let m = merge_record(&self.file.prs[idx], seen, &theirs, write_edits, hold);
            for &field in &m.writes {
                doc.set(pos, field, &m.mine)?;
                report.written = true;
            }
            let theirs = &theirs;
            report.conflicts.extend(m.conflicts.iter().map(|&field| Conflict {
                idx,
                field,
                theirs: theirs.clone(),
            }));
            merged.push((idx, m));
        }
        if report.written {
            doc.save(&self.path)?;
        }

        let settled = report.conflicts.is_empty() && !merged.iter().any(|(_, m)| m.held);
        for (idx, m) in merged {
            self.saved.prs[idx] = m.seen;
            if self.set_record(idx, m.mine) {
                report.loaded += 1;
            }
        }
        if settled && !report.written {
            self.file_stamp = new_stamp;
        }
        Ok(report)
    }

    /// Replace a record, and update the editors, the diff and the PR status. Returns true if the record
    /// changed. False otherwise.
    fn set_record(&mut self, idx: usize, new: PrRecord) -> bool {
        if self.file.prs[idx] == new {
            return false;
        }
        let old = std::mem::replace(&mut self.file.prs[idx], new);
        let new = &self.file.prs[idx];
        let e = &mut self.entries[idx];
        if editor_text(&e.title) != new.title {
            replace_editor(&mut e.title, &new.title, true, &self.clipboard);
        }
        if editor_text(&e.body) != new.body {
            replace_editor(&mut e.body, &new.body, false, &self.clipboard);
        }
        let source = |r: &PrRecord| {
            let (repo, base, head) = (r.repo.clone(), r.base.clone(), r.head.clone());
            (r.abs_dir.clone(), r.branch.clone(), r.push_remote.clone(), repo, base, head)
        };
        let source_changed = source(&old) != source(new);
        let pr_changed = old.pr != new.pr;
        if pr_changed {
            e.status = None;
            e.status_err = None;
            e.existing = None;
        }
        if source_changed || (pr_changed && new.pr.is_none()) {
            self.load(idx);
        }
        if pr_changed {
            self.refresh_status(idx);
        }
        true
    }

    /// Load the changes that other processes made to the JSON file. Unsaved edits stay unsaved.
    pub fn check_file(&mut self) {
        if self.file_stamp.is_some() && stamp(&self.path) == self.file_stamp {
            return;
        }
        let report = match self.sync(false) {
            Ok(report) => report,
            Err(e) => {
                // The first failure can come from a process that is still writing the file
                self.file_errors += 1;
                if self.file_errors == 2 {
                    self.error(format!("{e:#}"));
                }
                return;
            }
        };
        self.file_errors = 0;
        if report.loaded > 0 {
            self.info(format!("loaded changes to {} PR(s) from the JSON file", report.loaded));
        }
        let reported = (report.skipped, report.unlisted);
        if reported != self.reported {
            if reported.1 > self.reported.1 {
                self.info(format!("the JSON file has {} new PR(s), restart to list them", reported.1));
            }
            if let Some((idx, why)) = reported.0.iter().find(|s| !self.reported.0.contains(s)) {
                self.error(format!("{}: {why}", self.file.prs[*idx].key()));
            }
            self.reported = reported;
        }
    }

    /// Write the unsaved edits to the JSON file. Returns whether every edit is saved.
    pub fn save(&mut self) -> bool {
        self.save_edits(true)
    }

    fn save_edits(&mut self, ask: bool) -> bool {
        let report = match self.sync(true) {
            Ok(report) => report,
            Err(e) => {
                self.error(format!("save failed: {e:#}"));
                return false;
            }
        };
        let skipped: Vec<String> = report
            .skipped
            .iter()
            .filter(|(idx, _)| self.is_record_dirty(*idx))
            .map(|(idx, why)| format!("{}: {why}", self.file.prs[*idx].key()))
            .collect();
        let conflicts = report.conflicts.len();
        if !skipped.is_empty() {
            self.error(format!("not saved: {}", skipped.join("; ")));
        } else if conflicts > 0 {
            self.error(format!(
                "{conflicts} edit(s) not saved: the JSON file has other changes to these fields"
            ));
        } else if report.written {
            self.info(format!("saved {}", self.path.display()));
        } else {
            self.info("nothing to save");
        }
        if ask {
            self.ask_about(report.conflicts);
        }
        skipped.is_empty() && conflicts == 0
    }

    fn ask_about(&mut self, conflicts: Vec<Conflict>) {
        if !conflicts.is_empty() {
            self.popup = Some(Popup::Conflicts { conflicts, pos: 0, kept: false });
        }
    }

    fn on_conflict_key(&mut self, key: KeyEvent, conflicts: Vec<Conflict>, pos: usize, mut kept: bool) {
        let Conflict { idx, field, theirs } = &conflicts[pos];
        match key.code {
            KeyCode::Char('m') => {
                field.copy(theirs, &mut self.saved.prs[*idx]);
                kept = true;
            }
            KeyCode::Char('t') => {
                field.copy(theirs, &mut self.saved.prs[*idx]);
                let mut rec = self.file.prs[*idx].clone();
                field.copy(theirs, &mut rec);
                self.replacing = None;
                self.set_record(*idx, rec);
            }
            KeyCode::Esc => {}
            _ => {
                self.popup = Some(Popup::Conflicts { conflicts, pos, kept });
                return;
            }
        }
        if pos + 1 < conflicts.len() {
            self.popup = Some(Popup::Conflicts { conflicts, pos: pos + 1, kept });
        } else if kept {
            self.save_edits(false);
        } else if self.is_dirty() {
            self.info("the other edits stay unsaved");
        } else {
            self.info("loaded the values from the JSON file");
        }
    }

    /// Discard the unsaved title and body edits of the selected record.
    fn revert_selected(&mut self) {
        let idx = self.selected;
        let saved = &self.saved.prs[idx];
        let (title, body) = (saved.title.clone(), saved.body.clone());
        self.entries[idx].title = new_editor(&title, true, &self.clipboard);
        self.entries[idx].body = new_editor(&body, false, &self.clipboard);
        self.file.prs[idx].title = title;
        self.file.prs[idx].body = body;
        self.file_stamp = None;
        self.info("reverted edits");
    }

    fn toggle_approved(&mut self) {
        let idx = self.selected;
        let rec = &mut self.file.prs[idx];
        rec.approved = !rec.approved;
        let msg = if rec.approved { "approved" } else { "unapproved" };
        self.info(format!("{msg} {}", self.file.prs[idx].key()));
    }

    /// The state of the PR of a record on GitHub, from the loaded status or from the PR with the same head.
    fn pr_state(&self, idx: usize) -> Option<&str> {
        if self.is_merged(idx) {
            return Some("MERGED");
        }
        let e = &self.entries[idx];
        match (&e.status, &e.existing) {
            (Some(view), _) => Some(&view.state),
            (None, Some(ex)) => Some(&ex.state),
            (None, None) => None,
        }
    }

    pub fn matches_filter(&self, idx: usize) -> bool {
        let f = &self.filter;
        if !f.all_kinds() {
            let state = self.pr_state(idx);
            let remote = self.remote_branch(idx).map(RemoteBranch::state);
            let merged = state == Some("MERGED");
            let has_pr = state.is_some() || self.file.prs[idx].pr.is_some();
            // GitHub usually deletes the branch of a merged PR, so only records without a PR are unpushed
            let kinds = [
                (f.merged, merged),
                (f.opened, state == Some("OPEN")),
                (f.unpushed, !has_pr && remote == Some(RemoteState::NotPushed)),
                (f.local_diffs, !merged && matches!(remote, Some(RemoteState::Ahead | RemoteState::Differs))),
            ];
            let other = kinds.iter().all(|(_, is)| !is);
            if !(kinds.iter().any(|(on, is)| *on && *is) || (f.other && other)) {
                return false;
            }
        }
        if f.text.is_empty() {
            return true;
        }
        let text = f.text.to_lowercase();
        editor_text(&self.entries[idx].title).to_lowercase().contains(&text)
            || self.file.prs[idx].branch.to_lowercase().contains(&text)
    }

    /// The records shown in the list. The selected record stays shown after it stops matching the filter,
    /// until the selection moves away from it or the filter changes.
    pub fn visible(&self) -> Vec<usize> {
        (0..self.entries.len())
            .filter(|&i| self.matches_filter(i) || (i == self.selected && !self.no_selection))
            .collect()
    }

    pub fn has_selection(&self) -> bool {
        !self.no_selection && !self.entries.is_empty()
    }

    /// Report an error and return false if no PR is selected.
    fn require_selection(&mut self) -> bool {
        if !self.has_selection() {
            self.error("no PR matches the filter");
        }
        self.has_selection()
    }

    /// Select the first matching record if the selected record does not match the new filter.
    fn apply_filter(&mut self) {
        if self.entries.is_empty() || self.matches_filter(self.selected) {
            self.no_selection = false;
            return;
        }
        match (0..self.entries.len()).find(|&i| self.matches_filter(i)) {
            Some(i) => {
                self.selected = i;
                self.no_selection = false;
            }
            None => {
                self.no_selection = true;
                self.focus = Focus::List;
            }
        }
    }

    /// Move the selection within the rows of the list.
    fn move_selection(&mut self, to: Move) {
        let rows = self.visible();
        let Some(&last) = rows.last() else { return };
        let pos = rows.iter().position(|&i| i == self.selected).unwrap_or(0);
        self.selected = match to {
            Move::Next => rows[(pos + 1).min(rows.len() - 1)],
            Move::Prev => rows[pos.saturating_sub(1)],
            Move::PageDown => rows[(pos + self.list_page).min(rows.len() - 1)],
            Move::PageUp => rows[pos.saturating_sub(self.list_page)],
            Move::First => rows[0],
            Move::Last => last,
        };
    }

    fn can_open(&self, idx: usize) -> bool {
        self.file.prs[idx].pr.is_none() && self.entries[idx].busy.is_none()
    }

    /// The loaded remote branch of a record.
    pub fn remote_branch(&self, idx: usize) -> Option<&RemoteBranch> {
        match &self.entries[idx].diff {
            DiffSlot::Ready(info, _) => info.remote.as_ref().ok(),
            _ => None,
        }
    }

    /// The remote commit that a force push of the record would replace, if the record needs a push.
    fn push_target(&self, idx: usize) -> Option<String> {
        if self.entries[idx].busy.is_some() {
            return None;
        }
        self.remote_branch(idx).filter(|rb| rb.needs_push()).and_then(|rb| rb.remote.clone())
    }

    fn request_push_selected(&mut self) {
        let idx = self.selected;
        if let Some(expect) = self.push_target(idx) {
            self.popup = Some(Popup::ConfirmPush(vec![(idx, expect)]));
            return;
        }
        let why = match (&self.entries[idx].diff, self.remote_branch(idx)) {
            _ if self.entries[idx].busy.is_some() => "this PR is busy",
            (DiffSlot::Ready(info, _), None) if info.remote.is_err() => "the remote branch is unknown",
            (DiffSlot::Ready(..), Some(rb)) if rb.remote.is_none() => {
                "the branch is not pushed yet; opening the PR pushes it"
            }
            (DiffSlot::Ready(..), Some(_)) => "the remote branch is up to date",
            _ => "the branch is not loaded",
        };
        self.error(format!("nothing to push: {why}"));
    }

    fn request_push_all(&mut self) {
        let todo: Vec<(usize, String)> =
            self.visible().into_iter().filter_map(|i| self.push_target(i).map(|sha| (i, sha))).collect();
        if todo.is_empty() {
            self.error("no branches differ from their remote branches");
        } else {
            self.popup = Some(Popup::ConfirmPush(todo));
        }
    }

    fn start_push(&mut self, targets: Vec<(usize, String)>) {
        for (idx, expect) in targets {
            if self.entries[idx].busy.is_none() {
                self.entries[idx].busy = Some(Busy::Pushing);
                self.queue.push_back(Action::Push(idx, expect));
            }
        }
        self.run_next();
    }

    fn request_open_selected(&mut self) {
        let idx = self.selected;
        if !self.file.prs[idx].approved {
            self.error("approve the PR first with `a`");
        } else if !self.can_open(idx) {
            self.error("this PR is already open");
        } else {
            self.popup = Some(Popup::ConfirmOpen(vec![idx]));
        }
    }

    fn request_open_all(&mut self) {
        let todo: Vec<usize> =
            self.visible().into_iter().filter(|&i| self.file.prs[i].approved && self.can_open(i)).collect();
        if todo.is_empty() {
            self.error("no approved PRs left to open");
        } else {
            self.popup = Some(Popup::ConfirmOpen(todo));
        }
    }

    fn start_open(&mut self, indices: Vec<usize>) {
        // We save the file first so that the saved titles and bodies match the opened PRs
        let mut report = match self.sync(true) {
            Ok(report) => report,
            Err(e) => {
                self.error(format!("save failed: {e:#}"));
                return;
            }
        };
        if let Some((idx, why)) = report.skipped.iter().find(|(idx, _)| indices.contains(idx)) {
            self.error(format!("not opened: {}: {why}", self.file.prs[*idx].key()));
            return;
        }
        report.conflicts.retain(|c| indices.contains(&c.idx));
        if !report.conflicts.is_empty() {
            self.error("not opened: the JSON file has other changes to the fields that you edited");
            self.ask_about(report.conflicts);
            return;
        }
        for idx in indices {
            if self.can_open(idx) {
                self.entries[idx].busy = Some(Busy::Opening);
                self.queue.push_back(Action::Open(idx));
            }
        }
        self.run_next();
    }

    /// Run the queued actions one at a time.
    fn run_next(&mut self) {
        if self.running {
            return;
        }
        let Some(action) = self.queue.pop_front() else { return };
        if let Action::Open(idx) = action {
            self.check_file();
            self.sync_editors();
            let rec = &self.file.prs[idx];
            if rec.pr.is_some() || !rec.approved {
                let why = if rec.approved { "links a PR now" } else { "no longer approves it" };
                self.entries[idx].busy = None;
                self.error(format!("{}: not opened, the JSON file {why}", self.file.prs[idx].key()));
                self.run_next();
                return;
            }
        }
        self.running = true;
        match action {
            Action::Open(idx) => {
                let rec = self.file.prs[idx].clone();
                self.info(format!("opening {} ...", rec.key()));
                self.pool.submit(Job::Open { idx, title: rec.title.clone(), body: rec.body.clone(), rec });
            }
            Action::Push(idx, expect) => {
                let rec = self.file.prs[idx].clone();
                self.info(format!("pushing {} ...", rec.key()));
                self.pool.submit(Job::Push { idx, rec, expect });
            }
        }
    }

    pub fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.on_msg(msg);
        }
    }

    fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Loaded { idx, result } => {
                let e = &mut self.entries[idx];
                match result {
                    Ok(loaded) => {
                        let commits = &loaded.diff.commits;
                        let mut header = vec![format!("{} commit(s):", commits.len())];
                        header.extend(commits.iter().map(|c| format!("  {c}")));
                        header.push(String::new());
                        let view = DiffView::new(header, &loaded.diff.diff);
                        e.diff_scroll = e.diff_scroll.min(view.lines.len().saturating_sub(1));
                        e.diff = DiffSlot::Ready(Box::new(loaded.diff), view);
                        e.found = Found::default();
                        e.existing_err = loaded.existing_err;
                        let had_existing = e.existing.is_some();
                        e.existing = loaded.existing;
                        if let Some(ex) = e.existing.clone().filter(|ex| ex.state == "MERGED")
                            && self.file.prs[idx].pr.is_none()
                        {
                            self.mark_merged(idx, ex.number, ex.url, ex.merged_at);
                        } else if !had_existing && e.existing.is_some() {
                            self.refresh_status(idx);
                        }
                    }
                    Err(err) => e.diff = DiffSlot::Failed(err),
                }
            }
            Msg::Status { idx, result } => {
                let e = &mut self.entries[idx];
                e.status_loading = false;
                if let (Ok(view), Some(pr)) = (&result, &self.file.prs[idx].pr)
                    && view.number != pr.number
                {
                    // The record links another PR since we asked for the status
                    self.refresh_status(idx);
                    return;
                }
                match result {
                    Ok(view) => {
                        let merged = (view.state == "MERGED")
                            .then(|| (view.number, view.url.clone(), view.merged_at.clone()));
                        e.status = Some(view);
                        e.status_err = None;
                        if let Some((number, url, merged_at)) = merged
                            && !self.is_merged(idx)
                        {
                            self.mark_merged(idx, number, url, merged_at);
                        }
                    }
                    Err(err) => e.status_err = Some(err),
                }
            }
            Msg::Log { idx, line } => {
                let key = self.file.prs[idx].key();
                self.log.push(format!("[{key}] {line}"));
            }
            Msg::Opened { idx, result } => {
                self.running = false;
                self.entries[idx].busy = None;
                let key = self.file.prs[idx].key();
                match result {
                    Ok(OpenOutcome::Created(pr)) | Ok(OpenOutcome::Linked(pr)) => {
                        let msg = format!("{key}: PR #{} {}", pr.number, pr.url);
                        self.log.push(msg.clone());
                        self.entries[idx].existing = None;
                        if self.write_pr(idx, pr) {
                            self.message = Some((msg, false));
                        }
                        self.load(idx);
                        self.refresh_status(idx);
                    }
                    Ok(OpenOutcome::DryRun) => self.info(format!("{key}: dry run done, see the log (L)")),
                    Err(err) => self.error(format!("{key}: {err}")),
                }
                self.run_next();
            }
            Msg::Pushed { idx, result } => {
                self.running = false;
                self.entries[idx].busy = None;
                let key = self.file.prs[idx].key();
                match result {
                    Ok(PushOutcome::Pushed) => {
                        self.info(format!("{key}: pushed"));
                        self.load(idx);
                        self.refresh_status(idx);
                    }
                    Ok(PushOutcome::DryRun) => self.info(format!("{key}: dry run done, see the log (L)")),
                    Err(err) => self.error(format!("{key}: {err}")),
                }
                self.run_next();
            }
            Msg::Browsed { result } => {
                if let Err(err) = result {
                    self.error(err);
                }
            }
        }
    }

    /// Periodic work. The main loop calls this between events.
    pub fn tick(&mut self) {
        self.drain_messages();
        if self.no_selection {
            self.apply_filter();
        }
        if self.last_file_check.elapsed() >= FILE_CHECK_INTERVAL {
            self.last_file_check = Instant::now();
            self.check_file();
        }
        if self.last_refresh.elapsed() >= STATUS_REFRESH_INTERVAL {
            self.last_refresh = Instant::now();
            for idx in 0..self.entries.len() {
                self.refresh_status(idx);
            }
        }
    }

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            Event::Paste(text) if self.find_input.is_some() => {
                self.find.push_str(&text.lines().next().unwrap_or_default().replace('\t', "    "));
                self.find_first();
            }
            Event::Paste(text) if self.replacing.is_some() => {
                for c in text.replace("\r\n", "\n").chars() {
                    self.replace_next(c);
                }
            }
            Event::Paste(text) => {
                let focus = self.focus;
                if let Some(e) = self.entries.get_mut(self.selected) {
                    match focus {
                        Focus::Title => self.editor_events.on_paste_event(text, &mut e.title),
                        Focus::Body => self.editor_events.on_paste_event(text, &mut e.body),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn focused_editor(&mut self) -> Option<&mut EditorState> {
        let e = self.entries.get_mut(self.selected)?;
        match self.focus {
            Focus::Title => Some(&mut e.title),
            Focus::Body => Some(&mut e.body),
            _ => None,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if self.popup.is_some() {
            self.on_popup_key(key);
            return;
        }
        if self.cmdline.is_some() {
            self.on_cmdline_key(key);
            return;
        }
        if self.find_input.is_some() {
            self.on_find_key(key);
            return;
        }
        if self.entries.is_empty() {
            if matches!(key.code, KeyCode::Char('q')) || is_ctrl(&key, 'c') {
                self.quit = true;
            }
            return;
        }
        let ctrl_s = is_ctrl(&key, 's');
        if ctrl_s {
            self.save();
            return;
        }
        match self.focus {
            Focus::List => self.on_list_key(key),
            Focus::Diff => self.on_diff_key(key),
            Focus::Title | Focus::Body => self.on_editor_key(key),
        }
    }

    fn on_popup_key(&mut self, key: KeyEvent) {
        let Some(popup) = self.popup.take() else { return };
        match popup {
            Popup::ConfirmOpen(indices) => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.start_open(indices);
                } else {
                    self.info("cancelled");
                }
            }
            Popup::ConfirmPush(targets) => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.start_push(targets);
                } else {
                    self.info("cancelled");
                }
            }
            Popup::Quit => match key.code {
                KeyCode::Char('s') | KeyCode::Char('y') => {
                    if self.save() {
                        self.quit = true;
                    }
                }
                KeyCode::Char('d') | KeyCode::Char('n') => self.quit = true,
                _ => {}
            },
            Popup::Conflicts { conflicts, pos, kept } => self.on_conflict_key(key, conflicts, pos, kept),
            Popup::Filter { item } => self.on_filter_key(key, item),
            Popup::Log { scroll } | Popup::Help { scroll } => {
                let is_log = matches!(popup, Popup::Log { .. });
                let scroll = match key.code {
                    KeyCode::Char('j') | KeyCode::Down => scroll.saturating_add(1),
                    KeyCode::Char('k') | KeyCode::Up => scroll.saturating_sub(1),
                    KeyCode::PageDown | KeyCode::Char(' ') => scroll.saturating_add(10),
                    KeyCode::PageUp => scroll.saturating_sub(10),
                    KeyCode::Char('g') | KeyCode::Home => 0,
                    KeyCode::Char('G') | KeyCode::End => usize::MAX,
                    _ => return,
                };
                self.popup = Some(if is_log { Popup::Log { scroll } } else { Popup::Help { scroll } });
            }
        }
    }

    fn on_filter_key(&mut self, key: KeyEvent, item: FilterItem) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let mut item = item;
        match (item, key.code) {
            (_, KeyCode::Esc) => return,
            (_, KeyCode::Tab | KeyCode::Down) => item = item.step(true),
            (_, KeyCode::BackTab | KeyCode::Up) => item = item.step(false),
            (FilterItem::Text, KeyCode::Enter) => return,
            (FilterItem::Text, KeyCode::Backspace) => {
                self.filter.text.pop();
            }
            (FilterItem::Text, KeyCode::Char('u')) if ctrl => self.filter.text.clear(),
            (FilterItem::Text, KeyCode::Char(c)) if !ctrl => self.filter.text.push(c),
            (_, KeyCode::Char('j')) => item = item.step(true),
            (_, KeyCode::Char('k')) => item = item.step(false),
            (_, KeyCode::Char('q')) => return,
            (FilterItem::Clear, KeyCode::Enter | KeyCode::Char(' ')) => self.filter = Filter::default(),
            (_, KeyCode::Enter | KeyCode::Char(' ')) => {
                let f = &mut self.filter;
                let flag = match item {
                    FilterItem::Merged => &mut f.merged,
                    FilterItem::Opened => &mut f.opened,
                    FilterItem::Unpushed => &mut f.unpushed,
                    FilterItem::LocalDiffs => &mut f.local_diffs,
                    FilterItem::Other => &mut f.other,
                    FilterItem::Text | FilterItem::Clear => unreachable!(),
                };
                *flag = !*flag;
            }
            _ => {}
        }
        self.apply_filter();
        self.popup = Some(Popup::Filter { item });
    }

    fn on_cmdline_key(&mut self, key: KeyEvent) {
        let Some(line) = self.cmdline.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.cmdline = None,
            KeyCode::Enter => {
                let cmd = line.trim().to_string();
                self.cmdline = None;
                self.run_command(&cmd);
            }
            KeyCode::Backspace => {
                if line.pop().is_none() {
                    self.cmdline = None;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => line.push(c),
            _ => {}
        }
    }

    /// Run an ex-style command typed after `:`.
    pub fn run_command(&mut self, cmd: &str) {
        let in_editor = self.focus.is_editor();
        if let Some(text) = cmd.strip_prefix("find").filter(|t| t.is_empty() || t.starts_with(' ')) {
            self.run_find(text.trim());
            return;
        }
        match cmd {
            "" => {}
            "w" => {
                self.save();
            }
            "q" if in_editor => self.focus = Focus::List,
            "wq" | "x" if in_editor => {
                if self.save() {
                    self.focus = Focus::List;
                }
            }
            "q" | "qa" => self.request_quit(),
            "wq" | "x" | "wqa" | "xa" => {
                if self.save() {
                    self.quit = true;
                }
            }
            "q!" | "qa!" => self.quit = true,
            "e!" | "approve" | "open" | "push" if !self.require_selection() => {}
            "e!" => self.revert_selected(),
            "approve" => self.toggle_approved(),
            "open" => self.request_open_selected(),
            "openall" => self.request_open_all(),
            "push" => self.request_push_selected(),
            "pushall" => self.request_push_all(),
            "filter" => self.popup = Some(Popup::Filter { item: FilterItem::Merged }),
            "log" => self.popup = Some(Popup::Log { scroll: usize::MAX }),
            "diff" => self.toggle_diff(),
            "help" | "h" => self.popup = Some(Popup::Help { scroll: 0 }),
            _ => match cmd.parse::<usize>() {
                Ok(n) if n >= 1 && n <= self.entries.len() && !self.matches_filter(n - 1) => {
                    self.error(format!("PR {n} is hidden by the filter"))
                }
                Ok(n) if n >= 1 && n <= self.entries.len() => {
                    self.selected = n - 1;
                    self.no_selection = false;
                }
                _ => self.error(format!("unknown command :{cmd}")),
            },
        }
    }

    /// The pane after or before `focus` in the Tab order. The order skips the diff when it is hidden.
    fn cycle(&self, focus: Focus, forward: bool) -> Focus {
        let f = if forward { focus.next() } else { focus.prev() };
        if f == Focus::Diff && !self.show_diff { if forward { f.next() } else { f.prev() } } else { f }
    }

    pub fn is_typing_find(&self) -> bool {
        self.find_input.is_some()
    }

    /// Update the matches of a record if the searched text or the diff changed.
    pub fn refresh_found(&mut self, idx: usize) {
        let e = &mut self.entries[idx];
        if e.found.text == self.find {
            return;
        }
        let matches = match &e.diff {
            DiffSlot::Ready(_, view) => view.find(&self.find),
            _ => Vec::new(),
        };
        e.found = Found { text: self.find.clone(), matches, current: None };
    }

    fn start_find(&mut self) {
        self.message = None;
        let scroll = self.entries[self.selected].diff_scroll;
        self.find_input = Some(FindInput { text: std::mem::take(&mut self.find), scroll });
    }

    /// Run `:find`. Without a text, let the user type the searched text.
    fn run_find(&mut self, text: &str) {
        if !self.require_selection() {
            return;
        }
        self.show_diff = true;
        self.focus = Focus::Diff;
        if text.is_empty() {
            self.start_find();
            return;
        }
        self.message = None;
        self.find = text.to_string();
        self.find_first();
        self.report_no_match();
    }

    fn report_no_match(&mut self) {
        let e = &self.entries[self.selected];
        if !matches!(e.diff, DiffSlot::Ready(..)) {
            self.error("the diff is not loaded");
        } else if e.found.matches.is_empty() {
            self.error(format!("no matches for {:?}", self.find));
        }
    }

    /// Go to the first match at or after the line where the search started, and wrap around at the end.
    fn find_first(&mut self) {
        self.refresh_found(self.selected);
        let e = &mut self.entries[self.selected];
        if let Some(input) = &self.find_input {
            e.diff_scroll = input.scroll;
        }
        let from = e.diff_scroll;
        let pos = e.found.matches.iter().position(|m| m.line >= from).unwrap_or(0);
        self.go_to_match(pos);
    }

    /// Go to the next or previous match. We start from the current match if it is on the screen, and from the
    /// top of the screen otherwise.
    fn find_step(&mut self, forward: bool) {
        if self.find.is_empty() {
            self.error("no search is active, press / to find text in the diff");
            return;
        }
        self.refresh_found(self.selected);
        self.report_no_match();
        let e = &self.entries[self.selected];
        let n = e.found.matches.len();
        if n == 0 {
            return;
        }
        let top = e.diff_scroll;
        let screen = top..top + self.diff_height.max(1);
        let current = e.found.current.filter(|&i| screen.contains(&e.found.matches[i].line));
        let pos = match current {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => {
                let below = e.found.matches.partition_point(|m| m.line < top);
                if forward { below % n } else { (below + n - 1) % n }
            }
        };
        self.go_to_match(pos);
    }

    /// Make a match the current match, and scroll the diff if the match is not on the screen.
    fn go_to_match(&mut self, pos: usize) {
        let height = self.diff_height.max(1);
        let e = &mut self.entries[self.selected];
        let Some(m) = e.found.matches.get(pos) else { return };
        if !(e.diff_scroll..e.diff_scroll + height).contains(&m.line) {
            e.diff_scroll = m.line.saturating_sub(height / 3);
        }
        e.found.current = Some(pos);
    }

    fn on_find_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if !self.find.is_empty() => {
                self.find_input = None;
                self.report_no_match();
                return;
            }
            KeyCode::Backspace if !self.find.is_empty() => {
                self.find.pop();
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Backspace => {
                if let Some(input) = self.find_input.take() {
                    self.find = input.text;
                    self.entries[self.selected].diff_scroll = input.scroll;
                }
                return;
            }
            KeyCode::Char('u') if ctrl => self.find.clear(),
            KeyCode::Char(c) if !ctrl => self.find.push(c),
            _ => return,
        }
        self.find_first();
    }

    fn toggle_diff(&mut self) {
        self.show_diff = !self.show_diff;
        if !self.show_diff && self.focus == Focus::Diff {
            self.focus = Focus::List;
        }
        self.info(if self.show_diff { "diff shown" } else { "diff hidden" });
    }

    fn request_quit(&mut self) {
        if self.is_dirty() {
            self.popup = Some(Popup::Quit);
        } else {
            self.quit = true;
        }
    }

    fn on_list_key(&mut self, key: KeyEvent) {
        if !self.has_selection() {
            // Without a selected PR, we only handle the keys that do not act on one PR
            let global =
                matches!(key.code, KeyCode::Char('/' | ':' | '?' | 'L' | 'q' | 'w' | 'R' | 'D' | 'O' | 'F'));
            if !global && !is_ctrl(&key, 'c') {
                self.require_selection();
                return;
            }
        } else if self.on_diff_nav_key(key, true) {
            return;
        }
        let n = self.entries.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(Move::Next),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(Move::Prev),
            KeyCode::PageDown => self.move_selection(Move::PageDown),
            KeyCode::PageUp => self.move_selection(Move::PageUp),
            KeyCode::Char('g') | KeyCode::Home => self.move_selection(Move::First),
            KeyCode::Char('G') | KeyCode::End => self.move_selection(Move::Last),
            KeyCode::Char('/') => self.popup = Some(Popup::Filter { item: FilterItem::Merged }),
            KeyCode::Enter | KeyCode::Char('i') | KeyCode::Char('e') => self.focus = Focus::Body,
            KeyCode::Char('t') => self.focus = Focus::Title,
            KeyCode::Char('l') | KeyCode::Right if self.show_diff => self.focus = Focus::Diff,
            KeyCode::Char('D') => self.toggle_diff(),
            KeyCode::Tab => self.focus = self.cycle(self.focus, true),
            KeyCode::BackTab => self.focus = self.cycle(self.focus, false),
            KeyCode::Char('a') | KeyCode::Char(' ') => self.toggle_approved(),
            KeyCode::Char('o') => self.request_open_selected(),
            KeyCode::Char('O') => self.request_open_all(),
            KeyCode::Char('f') => self.request_push_selected(),
            KeyCode::Char('F') => self.request_push_all(),
            KeyCode::Char('r') => {
                self.load(self.selected);
                self.refresh_status(self.selected);
                self.info("refreshing");
            }
            KeyCode::Char('R') => {
                for idx in 0..n {
                    self.load(idx);
                    self.refresh_status(idx);
                }
                self.info("refreshing all");
            }
            KeyCode::Char('b') => match self.pr_url(self.selected) {
                Some(url) => {
                    let url = url.to_string();
                    self.pool.submit(Job::Browse { url });
                }
                None => self.error("no PR to open in the browser"),
            },
            KeyCode::Char('w') => {
                self.save();
            }
            KeyCode::Char('L') => self.popup = Some(Popup::Log { scroll: usize::MAX }),
            KeyCode::Char('?') => self.popup = Some(Popup::Help { scroll: 0 }),
            KeyCode::Char(':') => self.cmdline = Some(String::new()),
            KeyCode::Char('q') => self.request_quit(),
            _ if is_ctrl(&key, 'c') => self.request_quit(),
            _ => {}
        }
    }

    /// Scroll the diff of the selected record. In the list, only the keys that do not move the
    /// selection scroll the diff. Returns whether we handled the key.
    fn on_diff_nav_key(&mut self, key: KeyEvent, from_list: bool) -> bool {
        let half = (self.diff_height / 2).max(1);
        let page = self.diff_height.max(1);
        if !self.show_diff {
            return false;
        }
        let Some(e) = self.entries.get_mut(self.selected) else { return false };
        let DiffSlot::Ready(_, view) = &e.diff else {
            return !from_list && matches!(key.code, KeyCode::Char('j' | 'k' | 'g' | 'G' | ']' | '['));
        };
        let max = view.lines.len().saturating_sub(1);
        let cur = e.diff_scroll;

        if let Some(b) = self.pending_bracket.take() {
            // `]f`/`[f` and `]]`/`[[` jump between files
            let target = match (b, key.code) {
                (']', KeyCode::Char('f' | ']')) => view.next_file(cur),
                ('[', KeyCode::Char('f' | '[')) => view.prev_file(cur),
                _ => None,
            };
            if let Some(t) = target {
                e.diff_scroll = t;
            }
            return true;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let new = match key.code {
            KeyCode::Char('d') if ctrl => cur + half,
            KeyCode::Char('u') if ctrl => cur.saturating_sub(half),
            KeyCode::Char('f') if ctrl => cur + page,
            KeyCode::Char('b') if ctrl => cur.saturating_sub(page),
            KeyCode::Char('J') if from_list => cur + 1,
            KeyCode::Char('K') if from_list => cur.saturating_sub(1),
            KeyCode::PageDown if !from_list => cur + page,
            KeyCode::PageUp if !from_list => cur.saturating_sub(page),
            KeyCode::Char(c @ (']' | '[')) => {
                self.pending_bracket = Some(c);
                return true;
            }
            KeyCode::Char('j') | KeyCode::Down if !from_list => cur + 1,
            KeyCode::Char('k') | KeyCode::Up if !from_list => cur.saturating_sub(1),
            KeyCode::Char(' ') if !from_list => cur + page,
            KeyCode::Char('g') | KeyCode::Home if !from_list => 0,
            KeyCode::Char('G') | KeyCode::End if !from_list => max,
            _ => return false,
        };
        e.diff_scroll = new.min(max);
        true
    }

    fn on_diff_key(&mut self, key: KeyEvent) {
        if self.on_diff_nav_key(key, false) {
            return;
        }
        match key.code {
            KeyCode::Char('/') => self.start_find(),
            KeyCode::Char('n') => self.find_step(true),
            KeyCode::Char('N') => self.find_step(false),
            KeyCode::Esc if !self.find.is_empty() => self.find.clear(),
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('q') => {
                self.focus = Focus::List
            }
            KeyCode::Enter | KeyCode::Char('i') => self.focus = Focus::Body,
            KeyCode::Char('D') => self.toggle_diff(),
            KeyCode::Tab => self.focus = self.cycle(self.focus, true),
            KeyCode::BackTab => self.focus = self.cycle(self.focus, false),
            KeyCode::Char(':') => self.cmdline = Some(String::new()),
            KeyCode::Char('?') => self.popup = Some(Popup::Help { scroll: 0 }),
            KeyCode::Char('L') => self.popup = Some(Popup::Log { scroll: usize::MAX }),
            _ if is_ctrl(&key, 'c') => self.request_quit(),
            _ => {}
        }
    }

    fn on_editor_key(&mut self, key: KeyEvent) {
        let focus = self.focus;
        let Some(mode) = self.focused_editor().map(|s| s.mode) else { return };

        // Ctrl-C leaves insert, visual and search modes like Esc does
        let key = if is_ctrl(&key, 'c') && mode != EditorMode::Normal {
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        } else {
            key
        };

        if self.replacing.is_some() {
            self.on_replace_key(key);
            return;
        }
        if mode == EditorMode::Normal {
            if std::mem::take(&mut self.pending_replace) {
                if let KeyCode::Char(c) = key.code
                    && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    self.replace_char(c);
                }
                return;
            }
            if self.is_command_pending() {
                self.send_to_editor(key);
                return;
            }
            if std::mem::take(&mut self.pending_ctrl_w) {
                self.focus = match (focus, key.code) {
                    (_, KeyCode::Char('h')) => Focus::List,
                    (Focus::Title, KeyCode::Char('k')) if self.show_diff => Focus::Diff,
                    (Focus::Title, KeyCode::Char('j')) => Focus::Body,
                    (Focus::Body, KeyCode::Char('k')) => Focus::Title,
                    (_, KeyCode::Char('w')) => self.cycle(focus, true),
                    _ => focus,
                };
                return;
            }
            match key.code {
                KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.pending_ctrl_w = true;
                    return;
                }
                KeyCode::Esc => {
                    self.focus = Focus::List;
                    return;
                }
                KeyCode::Char(':') => {
                    self.cmdline = Some(String::new());
                    return;
                }
                KeyCode::Char('r') if key.modifiers.is_empty() => {
                    self.pending_replace = true;
                    return;
                }
                KeyCode::Char('R') => {
                    self.start_replacing();
                    return;
                }
                KeyCode::Tab => {
                    self.focus = self.cycle(focus, true);
                    return;
                }
                KeyCode::BackTab => {
                    self.focus = self.cycle(focus, false);
                    return;
                }
                KeyCode::Enter if focus == Focus::Title => {
                    self.focus = Focus::Body;
                    return;
                }
                _ if is_ctrl(&key, 'c') => {
                    self.request_quit();
                    return;
                }
                _ => {}
            }
        } else if focus == Focus::Title && key.code == KeyCode::Enter && mode == EditorMode::Insert {
            // Enter in the title moves on to the body
            self.send_to_editor(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            self.focus = Focus::Body;
            return;
        }
        self.send_to_editor(key);
    }

    /// Whether the editor waits for the rest of a command, such as `d` or `f`.
    fn is_command_pending(&self) -> bool {
        // edtui does not expose this state, so we check if `i` still enters insert mode in a copy
        let mut events = self.editor_events.clone();
        let mut state = EditorState::default();
        events.on_key_event(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE), &mut state);
        state.mode != EditorMode::Insert
    }

    /// Replace the character under the cursor. We bind `r` to the replacement so that `.` can repeat it.
    fn replace_char(&mut self, c: char) {
        let key = KeyEventRegister::n(vec![KeyInput::new('r')]);
        self.editor_events.key_handler.insert(key, ReplaceChar(c));
        self.send_to_editor(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    }

    pub fn is_replacing(&self) -> bool {
        self.replacing.is_some()
    }

    fn start_replacing(&mut self) {
        let Some(state) = self.focused_editor() else { return };
        state.capture();
        state.mode = EditorMode::Insert;
        self.replacing = Some(Vec::new());
    }

    fn stop_replacing(&mut self) {
        self.replacing = None;
        if let Some(state) = self.focused_editor() {
            state.mode = EditorMode::Normal;
            state.cursor.col = state.cursor.col.saturating_sub(1);
        }
    }

    /// Type a character over the character under the cursor.
    fn replace_next(&mut self, c: char) {
        let in_title = self.focus == Focus::Title;
        let Some(state) = self.focused_editor() else { return };
        let replaced = if c == '\n' {
            if in_title {
                return;
            }
            state.execute(LineBreak(1));
            Replaced::LineBreak
        } else if let Some(old) = state.lines.get_mut(state.cursor) {
            let old = std::mem::replace(old, c);
            state.cursor.col += 1;
            Replaced::Char(old)
        } else {
            state.execute(InsertChar(c));
            Replaced::Added
        };
        self.replacing.get_or_insert_default().push(replaced);
    }

    /// Revert the last change in replace mode. Without a change to revert, only move the cursor.
    fn replace_back(&mut self) {
        let last = self.replacing.as_mut().and_then(Vec::pop);
        let Some(state) = self.focused_editor() else { return };
        if let Some(Replaced::LineBreak) = last {
            state.execute(DeleteChar(1));
            return;
        }
        state.cursor.col = state.cursor.col.saturating_sub(1);
        match last {
            Some(Replaced::Char(old)) => {
                if let Some(c) = state.lines.get_mut(state.cursor) {
                    *c = old;
                }
            }
            Some(Replaced::Added) => {
                state.lines.remove(state.cursor);
            }
            Some(Replaced::LineBreak) | None => {}
        }
    }

    fn on_replace_key(&mut self, key: KeyEvent) {
        let modified = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.stop_replacing(),
            KeyCode::Enter if self.focus == Focus::Title => {
                self.stop_replacing();
                self.focus = Focus::Body;
            }
            KeyCode::Enter => self.replace_next('\n'),
            KeyCode::Tab => self.replace_next('\t'),
            KeyCode::Backspace => self.replace_back(),
            KeyCode::Char(c) if !modified => self.replace_next(c),
            _ => {
                // The other keys can move the cursor, so Backspace can no longer revert the changes
                self.replacing = Some(Vec::new());
                self.send_to_editor(key);
            }
        }
    }

    fn send_to_editor(&mut self, mut key: KeyEvent) {
        // edtui binds uppercase letters with SHIFT, which some terminals do not report, so we add SHIFT
        if let KeyCode::Char(c) = key.code
            && c.is_ascii_uppercase()
        {
            key.modifiers |= KeyModifiers::SHIFT;
        }
        let Some(e) = self.entries.get_mut(self.selected) else { return };
        let state = match self.focus {
            Focus::Title => &mut e.title,
            Focus::Body => &mut e.body,
            _ => return,
        };
        self.editor_events.on_key_event(key, state);
    }
}

#[derive(Debug, Clone, Copy)]
enum Move {
    Next,
    Prev,
    PageDown,
    PageUp,
    First,
    Last,
}

fn is_ctrl(key: &KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c)
}

//! Styling of `git diff --stat --patch` output.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Header,
    FileHeader,
    Hunk,
    Added,
    Removed,
    Context,
}

#[derive(Debug, Clone)]
pub struct DiffView {
    pub lines: Vec<(LineKind, String)>,
    /// Indices into `lines` where each file's patch starts.
    pub file_starts: Vec<usize>,
}

impl DiffView {
    /// `header` lines go above the patch, such as the commit list.
    pub fn new(header: Vec<String>, diff: &str) -> DiffView {
        let mut lines: Vec<(LineKind, String)> = header.into_iter().map(|l| (LineKind::Header, l)).collect();
        let mut file_starts = Vec::new();
        let mut in_patch = false;
        for raw in diff.lines() {
            let line = raw.replace('\t', "    ");
            let kind = if line.starts_with("diff --git ") {
                in_patch = true;
                file_starts.push(lines.len());
                LineKind::FileHeader
            } else if !in_patch {
                LineKind::Header
            } else if line.starts_with("@@") {
                LineKind::Hunk
            } else if line.starts_with("+++ ") || line.starts_with("--- ") {
                LineKind::FileHeader
            } else if line.starts_with('+') {
                LineKind::Added
            } else if line.starts_with('-') {
                LineKind::Removed
            } else if line.starts_with(' ') || line.is_empty() || line.starts_with('\\') {
                LineKind::Context
            } else {
                LineKind::FileHeader
            };
            lines.push((kind, line));
        }
        DiffView { lines, file_starts }
    }

    /// The start of the next file after line `from`, if any.
    pub fn next_file(&self, from: usize) -> Option<usize> {
        self.file_starts.iter().copied().find(|&s| s > from)
    }

    /// The start of the last file before line `from`, if any.
    pub fn prev_file(&self, from: usize) -> Option<usize> {
        self.file_starts.iter().copied().rev().find(|&s| s < from)
    }

    pub fn styled(&self, range: std::ops::Range<usize>) -> Vec<Line<'_>> {
        let end = range.end.min(self.lines.len());
        let start = range.start.min(end);
        self.lines[start..end].iter().map(|(kind, text)| Line::styled(text.as_str(), style(*kind))).collect()
    }
}

fn style(kind: LineKind) -> Style {
    match kind {
        LineKind::Header => Style::new().fg(Color::Yellow),
        LineKind::FileHeader => Style::new().add_modifier(Modifier::BOLD),
        LineKind::Hunk => Style::new().fg(Color::Cyan),
        LineKind::Added => Style::new().fg(Color::Green),
        LineKind::Removed => Style::new().fg(Color::Red),
        LineKind::Context => Style::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = " a.txt | 2 +-\n 1 file changed\n\ndiff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n ctx\ndiff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -0,0 +1 @@\n+x\n";

    #[test]
    fn kinds_and_files() {
        let v = DiffView::new(vec!["abc123 Commit".into()], DIFF);
        let kinds: Vec<LineKind> = v.lines.iter().map(|(k, _)| *k).collect();
        use LineKind::*;
        assert_eq!(
            kinds,
            vec![
                Header, Header, Header, Header, FileHeader, FileHeader, FileHeader, FileHeader, Hunk,
                Removed, Added, Context, FileHeader, FileHeader, FileHeader, Hunk, Added
            ]
        );
        assert_eq!(v.file_starts, vec![4, 12]);
        assert_eq!(v.next_file(0), Some(4));
        assert_eq!(v.next_file(4), Some(12));
        assert_eq!(v.next_file(12), None);
        assert_eq!(v.prev_file(12), Some(4));
        assert_eq!(v.prev_file(4), None);
        assert_eq!(v.styled(15..100).len(), 2);
    }
}

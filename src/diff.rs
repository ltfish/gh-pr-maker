//! Styling of `git diff --stat --patch` output.

use std::ops::Range;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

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

/// A match of the searched text in a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// The index of the line in `DiffView::lines`.
    pub line: usize,
    /// The matched bytes of the line.
    pub range: Range<usize>,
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

    /// The matches of `text`, from top to bottom. We ignore case unless `text` has an uppercase letter.
    pub fn find(&self, text: &str) -> Vec<Match> {
        if text.is_empty() {
            return Vec::new();
        }
        let match_case = text.chars().any(char::is_uppercase);
        let lower: String = text.chars().flat_map(char::to_lowercase).collect();
        let mut out = Vec::new();
        for (line, (_, s)) in self.lines.iter().enumerate() {
            if match_case {
                out.extend(s.match_indices(text).map(|(i, m)| Match { line, range: i..i + m.len() }));
            } else if s.is_ascii() {
                let hay = s.to_ascii_lowercase();
                out.extend(hay.match_indices(&lower).map(|(i, m)| Match { line, range: i..i + m.len() }));
            } else {
                // Lowercasing can change the length of a character, so we map each byte to its character
                let mut hay = String::new();
                let mut origin = Vec::new();
                for (i, c) in s.char_indices() {
                    hay.extend(c.to_lowercase());
                    origin.resize(hay.len(), i..i + c.len_utf8());
                }
                out.extend(
                    hay.match_indices(&lower)
                        .map(|(i, m)| Match { line, range: origin[i].start..origin[i + m.len() - 1].end }),
                );
            }
        }
        out
    }

    /// The styled lines in `range`, with `matches` highlighted. `current` is the index of the current match.
    pub fn styled(&self, range: Range<usize>, matches: &[Match], current: Option<usize>) -> Vec<Line<'_>> {
        let end = range.end.min(self.lines.len());
        let start = range.start.min(end);
        let mut next = matches.partition_point(|m| m.line < start);
        let mut out = Vec::with_capacity(end - start);
        for (i, (kind, text)) in self.lines[start..end].iter().enumerate() {
            let mut spans = Vec::new();
            let mut pos = 0;
            while let Some(m) = matches.get(next).filter(|m| m.line == start + i) {
                let bg = if current == Some(next) { Color::Magenta } else { Color::Yellow };
                spans.push(Span::raw(&text[pos..m.range.start]));
                spans.push(Span::styled(&text[m.range.clone()], Style::new().fg(Color::Black).bg(bg)));
                pos = m.range.end;
                next += 1;
            }
            spans.push(Span::raw(&text[pos..]));
            out.push(Line::from(spans).style(style(*kind)));
        }
        out
    }

    /// The columns of a match on the screen.
    pub fn columns(&self, m: &Match) -> Range<usize> {
        let text = &self.lines[m.line].1;
        let start = Span::raw(&text[..m.range.start]).width();
        start..start + Span::raw(&text[m.range.clone()]).width()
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
        assert_eq!(v.styled(15..100, &[], None).len(), 2);
    }

    #[test]
    fn find_matches() {
        let v = DiffView::new(Vec::new(), "diff --git a/a b/a\n+Foo foo\n-İx FOO é\n ctx");
        let found = |text: &str| -> Vec<(usize, &str)> {
            v.find(text).into_iter().map(|m| (m.line, &v.lines[m.line].1[m.range])).collect()
        };
        assert_eq!(found("foo"), vec![(1, "Foo"), (1, "foo"), (2, "FOO")]);
        assert_eq!(found("Foo"), vec![(1, "Foo")]);
        assert_eq!(found("+foo"), vec![(1, "+Foo")]);
        assert_eq!(found("x foo é"), vec![(2, "x FOO é")]);
        assert_eq!(found("i"), vec![(0, "i"), (0, "i"), (2, "İ")]);
        assert!(found("").is_empty() && found("bar").is_empty());

        let matches = v.find("foo");
        let lines = v.styled(1..3, &matches, Some(1));
        let bg = |line: usize| -> Vec<_> {
            lines[line].spans.iter().filter_map(|s| s.style.bg.map(|bg| (s.content.as_ref(), bg))).collect()
        };
        assert_eq!(bg(0), vec![("Foo", Color::Yellow), ("foo", Color::Magenta)]);
        assert_eq!(bg(1), vec![("FOO", Color::Yellow)]);
        assert_eq!(v.columns(&matches[1]), 5..8);
    }
}

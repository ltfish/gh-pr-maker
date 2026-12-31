//! Rendering.

use edtui::{EditorMode, EditorState, EditorTheme, EditorView};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};

use crate::app::{App, Busy, DiffSlot, FilterItem, Focus, Popup};
use crate::gh::PrView;
use crate::ops::{RemoteBranch, RemoteState};

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, bar] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(32), Constraint::Percentage(68)]).areas(main);
    let [diff_area, editor_area] = if app.show_diff {
        Layout::vertical([Constraint::Percentage(58), Constraint::Percentage(42)]).areas(right)
    } else {
        [Rect::default(), right]
    };

    draw_list(f, app, left);
    if app.entries.is_empty() {
        let p = Paragraph::new("The file has no PR records.").block(pane("Diff", false));
        f.render_widget(p, right);
    } else if !app.has_selection() {
        let p = Paragraph::new("No PR is selected. Press / to change the filter.").block(pane("Diff", false));
        f.render_widget(p, right);
    } else {
        if app.show_diff {
            draw_diff(f, app, diff_area);
        }
        draw_editor(f, app, editor_area);
    }
    draw_bar(f, app, bar);
    draw_popup(f, app);
}

fn pane(title: &str, focused: bool) -> Block<'_> {
    let block = Block::bordered().title(format!(" {title} "));
    if focused {
        block.border_type(BorderType::Thick).border_style(Style::new().fg(Color::Cyan))
    } else {
        block.border_style(Style::new().fg(Color::DarkGray))
    }
}

fn state_style(state: &str, draft: bool) -> Style {
    match state {
        "OPEN" if draft => Style::new().fg(Color::Gray),
        "OPEN" => Style::new().fg(Color::Green),
        "MERGED" => Style::new().fg(Color::Magenta),
        "CLOSED" => Style::new().fg(Color::Red),
        _ => Style::new(),
    }
}

/// A short summary of a PR, such as `#12 OPEN ✓3 ✗1`.
fn status_spans(view: &PrView) -> Vec<Span<'static>> {
    let state = if view.is_draft && view.state == "OPEN" { "DRAFT" } else { view.state.as_str() };
    let mut spans =
        vec![Span::styled(format!("#{} {state}", view.number), state_style(&view.state, view.is_draft))];
    let c = view.checks();
    if c.failed > 0 {
        spans.push(Span::styled(format!(" ✗{}", c.failed), Style::new().fg(Color::Red)));
    }
    if c.pending > 0 {
        spans.push(Span::styled(format!(" ●{}", c.pending), Style::new().fg(Color::Yellow)));
    }
    if c.passed > 0 && c.failed == 0 && c.pending == 0 {
        spans.push(Span::styled(" ✓", Style::new().fg(Color::Green)));
    }
    match view.review_decision.as_deref() {
        Some("APPROVED") => spans.push(Span::styled(" approved", Style::new().fg(Color::Green))),
        Some("CHANGES_REQUESTED") => spans.push(Span::styled(" changes", Style::new().fg(Color::Red))),
        _ => {}
    }
    spans
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    let width = area.width.saturating_sub(4) as usize;
    let rows = app.visible();
    let items: Vec<ListItem> = rows
        .iter()
        .map(|&idx| {
            let rec = app.record(idx);
            let e = &app.entries[idx];
            let mark = if rec.approved {
                Span::styled("✓ ", Style::new().fg(Color::Green).bold())
            } else {
                Span::styled("· ", Style::new().fg(Color::DarkGray))
            };
            let edited = if app.is_edited(idx) { "*" } else { "" };
            let title = format!("{edited}{}", crate::app::editor_text(&e.title));
            let line1 = Line::from(vec![mark, Span::raw(truncate(&title, width.saturating_sub(2)))]);

            let mut line2 = vec![Span::raw("  ")];
            match e.busy {
                Some(Busy::Opening) => line2.push(Span::styled("opening… ", Style::new().fg(Color::Yellow))),
                Some(Busy::Pushing) => line2.push(Span::styled("pushing… ", Style::new().fg(Color::Yellow))),
                None => {}
            }
            match (&rec.pr, &e.status, &e.existing) {
                (Some(_), Some(view), _) => line2.extend(status_spans(view)),
                (Some(pr), None, _) if pr.is_merged() => {
                    line2.push(Span::styled(format!("#{} MERGED", pr.number), state_style("MERGED", false)))
                }
                (Some(pr), None, _) => {
                    line2.push(Span::styled(format!("#{}", pr.number), Style::new().fg(Color::Green)))
                }
                (None, _, Some(ex)) => line2.push(Span::styled(
                    format!("#{} exists ({})", ex.number, ex.state.to_lowercase()),
                    Style::new().fg(Color::Yellow),
                )),
                (None, _, None) => line2.push(Span::styled("not opened", Style::new().fg(Color::DarkGray))),
            }
            match app.remote_branch(idx) {
                Some(rb) if rb.state() == RemoteState::Ahead => {
                    line2.push(Span::styled(format!(" ↑{}", rb.ahead), Style::new().fg(Color::Cyan)))
                }
                Some(rb) if rb.state() == RemoteState::Differs => {
                    line2.push(Span::styled(" ± differs", Style::new().fg(Color::Yellow)))
                }
                _ => {}
            }
            let dir = rec.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            line2.push(Span::styled(
                truncate(&format!("  {dir}:{}", rec.branch), width),
                Style::new().fg(Color::DarkGray),
            ));
            ListItem::new(vec![line1, Line::from(line2)])
        })
        .collect();
    let approved = app.file.prs.iter().filter(|r| r.approved).count();
    let opened = app.file.prs.iter().filter(|r| r.pr.is_some()).count();
    let pos = rows.iter().position(|&i| i == app.selected && app.has_selection());
    let pos_text = pos.map_or("-".to_string(), |p| (p + 1).to_string());
    let title = if app.filter.is_active() {
        format!(
            "PRs {pos_text}/{} (of {}) · approved {approved} · opened {opened}",
            rows.len(),
            app.entries.len()
        )
    } else {
        format!("PRs {pos_text}/{} · approved {approved} · opened {opened}", app.entries.len())
    };
    let mut block = pane(&title, app.focus == Focus::List);
    if app.filter.is_active() {
        block = block.title_bottom(
            Line::styled(format!(" filter: {} ", app.filter.describe()), Style::new().fg(Color::Yellow))
                .left_aligned(),
        );
    }
    if rows.is_empty() && !app.entries.is_empty() {
        let p = Paragraph::new("No PRs match the filter.").dark_gray().block(block);
        f.render_widget(p, area);
        return;
    }
    // Each PR takes two lines
    app.list_page = (block.inner(area).height as usize / 2).max(1);
    let offset = app.list_offset.min(rows.len().saturating_sub(app.list_page));
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(Color::Rgb(40, 44, 52)).add_modifier(Modifier::BOLD));
    let mut state = ListState::default().with_offset(offset).with_selected(pos);
    f.render_stateful_widget(list, area, &mut state);
    app.list_offset = state.offset();
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let idx = app.selected;
    let rec = app.record(idx).clone();
    let focused = app.focus == Focus::Diff;
    let e = &app.entries[idx];

    let mut head: Vec<Line> = Vec::new();
    let title = match &e.diff {
        DiffSlot::Ready(info, _) => {
            let r = &info.resolved;
            format!("Diff · {} · {} ← {}", r.repo, r.base, r.head)
        }
        _ => format!("Diff · {}", rec.branch),
    };
    if let Some(view) = &e.status {
        let mut spans = vec![Span::raw("PR ")];
        spans.extend(status_spans(view));
        let c = view.checks();
        if c.total() > 0 {
            spans.push(Span::raw(format!(
                " · checks {} passed, {} failed, {} pending",
                c.passed, c.failed, c.pending
            )));
        }
        if let Some(m) = view.mergeable.as_deref().filter(|m| !m.is_empty()) {
            spans.push(Span::raw(format!(" · {}", m.to_lowercase())));
        }
        if let Some(d) = view.review_decision.as_deref().filter(|d| !d.is_empty()) {
            spans.push(Span::raw(format!(" · {}", d.to_lowercase().replace('_', " "))));
        }
        head.push(Line::from(spans));
        head.push(Line::styled(view.url.clone(), Style::new().fg(Color::Blue).underlined()));
    } else if let Some(pr) = &rec.pr {
        head.push(match &pr.merged_at {
            Some(at) => Line::styled(
                format!("PR #{} merged {} {}", pr.number, at.get(..10).unwrap_or(at), pr.url),
                state_style("MERGED", false),
            ),
            None => Line::styled(format!("PR #{} {}", pr.number, pr.url), Style::new().fg(Color::Green)),
        });
    }
    if let Some(err) = e.status_err.as_ref().or(e.existing_err.as_ref()) {
        head.push(Line::styled(format!("GitHub: {err}"), Style::new().fg(Color::Red)));
    }
    if let DiffSlot::Ready(info, _) = &e.diff {
        let name = format!("{}/{}", info.resolved.push_remote, info.resolved.remote_branch);
        head.push(match &info.remote {
            Ok(rb) => remote_line(&name, rb),
            Err(err) => Line::styled(format!("{name}: {err}"), Style::new().fg(Color::Red)),
        });
    }

    app.refresh_found(idx);
    let e = &app.entries[idx];
    let mut block = pane(&title, focused);
    if !app.find.is_empty() && matches!(e.diff, DiffSlot::Ready(..)) {
        let count = match (e.found.matches.len(), e.found.current) {
            (0, _) => "no matches".to_string(),
            (1, None) => "1 match".to_string(),
            (n, None) => format!("{n} matches"),
            (n, Some(i)) => format!("{}/{n}", i + 1),
        };
        let text = truncate(&format!("{:?}", app.find), (area.width as usize).saturating_sub(40).max(10));
        block = block.title_bottom(
            Line::styled(format!(" find: {text} {count} "), Style::new().fg(Color::Yellow)).left_aligned(),
        );
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    let head_h = (head.len() as u16).min(inner.height.saturating_sub(1));
    let [head_area, body_area] =
        Layout::vertical([Constraint::Length(head_h), Constraint::Min(0)]).areas(inner);
    f.render_widget(Paragraph::new(head).wrap(Wrap { trim: false }), head_area);
    app.diff_height = body_area.height as usize;

    let e = &app.entries[idx];
    match &e.diff {
        DiffSlot::Loading => f.render_widget(Paragraph::new("loading…").dark_gray(), body_area),
        DiffSlot::Failed(err) => f.render_widget(
            Paragraph::new(err.as_str()).style(Style::new().fg(Color::Red)).wrap(Wrap { trim: false }),
            body_area,
        ),
        DiffSlot::Ready(_, view) => {
            let start = e.diff_scroll;
            let screen = start..start + body_area.height as usize;
            // We shift long lines to the left when the current match is past the right edge
            let shift = e
                .found
                .current
                .and_then(|i| e.found.matches.get(i))
                .filter(|m| screen.contains(&m.line))
                .map(|m| view.columns(m))
                .filter(|cols| cols.end > body_area.width as usize)
                .map_or(0, |cols| (cols.end + 10).saturating_sub(body_area.width as usize).min(cols.start));
            let lines = view.styled(screen, &e.found.matches, e.found.current);
            let shift = u16::try_from(shift).unwrap_or(u16::MAX);
            f.render_widget(Paragraph::new(lines).scroll((0, shift)), body_area);
            if view.lines.len() > body_area.height as usize {
                let pos = format!(" {}/{} ", start + 1, view.lines.len());
                let w = pos.len() as u16;
                if area.width > w + 2 {
                    let r = Rect::new(area.x + area.width - w - 1, area.y + area.height - 1, w, 1);
                    f.render_widget(Span::styled(pos, Style::new().fg(Color::DarkGray)), r);
                }
            }
        }
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

fn remote_line(name: &str, rb: &RemoteBranch) -> Line<'static> {
    let remote = rb.remote.as_deref().unwrap_or("");
    let (text, color) = match rb.state() {
        RemoteState::NotPushed => (format!("{name}: not pushed"), Color::DarkGray),
        RemoteState::UpToDate => (format!("{name}: up to date at {}", short(&rb.local)), Color::DarkGray),
        RemoteState::Ahead => (
            format!(
                "{name}: {} new local commit(s) to push, {} → {}",
                rb.ahead,
                short(remote),
                short(&rb.local)
            ),
            Color::Cyan,
        ),
        RemoteState::Differs => (
            format!(
                "{name}: differs, local {} ({} new), remote {} ({} not in local); f force pushes",
                short(&rb.local),
                rb.ahead,
                short(remote),
                rb.behind
            ),
            Color::Yellow,
        ),
    };
    Line::styled(text, Style::new().fg(color))
}

fn mode_label(mode: EditorMode, replacing: bool) -> Span<'static> {
    let (text, color) = match mode {
        _ if replacing => ("REPLACE", Color::Red),
        EditorMode::Normal => ("NORMAL", Color::Blue),
        EditorMode::Insert => ("INSERT", Color::Green),
        EditorMode::Visual => ("VISUAL", Color::Magenta),
        EditorMode::Search => ("SEARCH", Color::Yellow),
    };
    Span::styled(format!(" {text} "), Style::new().fg(Color::Black).bg(color).bold())
}

fn editor_view<'a>(
    state: &'a mut EditorState,
    block: Block<'a>,
    focused: bool,
    wrap: bool,
) -> EditorView<'a, 'a> {
    let mut theme = EditorTheme::default()
        .base(Style::new())
        .block(block)
        .selection_style(Style::new().bg(Color::Rgb(70, 70, 110)))
        .cursor_style(Style::new().add_modifier(Modifier::REVERSED))
        .hide_status_line();
    if !focused {
        theme = theme.hide_cursor();
    }
    EditorView::new(state).theme(theme).wrap(wrap)
}

fn draw_editor(f: &mut Frame, app: &mut App, area: Rect) {
    let idx = app.selected;
    let focus = app.focus;
    let replacing = app.is_replacing();
    let [title_area, body_area] = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).areas(area);
    let e = &mut app.entries[idx];

    let title_focused = focus == Focus::Title;
    let mut title_block = pane("Title", title_focused);
    if title_focused {
        title_block = title_block.title(Line::from(mode_label(e.title.mode, replacing)).right_aligned());
    }
    f.render_widget(editor_view(&mut e.title, title_block, title_focused, false), title_area);

    let body_focused = focus == Focus::Body;
    let mut body_block = pane("Body", body_focused);
    if body_focused {
        body_block = body_block.title(Line::from(mode_label(e.body.mode, replacing)).right_aligned());
    }
    f.render_widget(editor_view(&mut e.body, body_block, body_focused, true), body_area);
}

fn draw_bar(f: &mut Frame, app: &App, area: Rect) {
    if let Some(cmd) = &app.cmdline {
        f.render_widget(Paragraph::new(format!(":{cmd}")), area);
        f.set_cursor_position((area.x + 1 + cmd.chars().count() as u16, area.y));
        return;
    }
    if app.is_typing_find() {
        f.render_widget(Paragraph::new(format!("/{}", app.find)), area);
        f.set_cursor_position((area.x + 1 + Line::raw(app.find.as_str()).width() as u16, area.y));
        return;
    }
    let hints = match app.focus {
        Focus::List => {
            "j/k move · / filter · a approve · o open · O open all · f push · e edit · D diff · r refresh · b browser · w save · L log · ? help · q quit"
        }
        Focus::Diff => {
            "j/k scroll · ^d/^u half page · / find · n/N match · ]f/[f file · D hide · h back · ? help"
        }
        Focus::Title | Focus::Body => {
            "vim keys · :w save · :q back · Esc (normal) back · ^w h/j/k move · Tab next"
        }
    };
    let mut spans = Vec::new();
    if app.tools.dry_run {
        spans.push(Span::styled(" DRY RUN ", Style::new().fg(Color::Black).bg(Color::Yellow)));
        spans.push(Span::raw(" "));
    }
    if app.is_dirty() {
        spans.push(Span::styled("[+] ", Style::new().fg(Color::Yellow)));
    }
    if !app.show_diff {
        spans.push(Span::styled("[diff hidden] ", Style::new().fg(Color::DarkGray)));
    }
    if app.filter.is_active() {
        spans.push(Span::styled("[filtered] ", Style::new().fg(Color::Yellow)));
    }
    match &app.message {
        Some((msg, is_err)) => {
            let style = if *is_err { Style::new().fg(Color::Red) } else { Style::new() };
            spans.push(Span::styled(msg.clone(), style));
            spans.push(Span::styled(format!("  ·  {hints}"), Style::new().fg(Color::DarkGray)));
        }
        None => spans.push(Span::styled(hints, Style::new().fg(Color::DarkGray))),
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn centered(area: Rect, w_pct: u16, h_pct: u16) -> Rect {
    let [_, mid, _] = Layout::vertical([
        Constraint::Percentage((100 - h_pct) / 2),
        Constraint::Percentage(h_pct),
        Constraint::Fill(1),
    ])
    .areas(area);
    let [_, c, _] = Layout::horizontal([
        Constraint::Percentage((100 - w_pct) / 2),
        Constraint::Percentage(w_pct),
        Constraint::Fill(1),
    ])
    .areas(mid);
    c
}

/// The number of lines that the conflict dialog shows of each value.
const CONFLICT_LINES: usize = 6;

pub const HELP: &str = "\
List
  j/k, g/G        move the selection
  PgUp/PgDn       move the selection by one page
  /               filter the list by PR kind, title and branch
  a or Space      approve or unapprove the PR
  o               open the selected approved PR (push, then gh pr create)
  O               open every shown approved PR that is not open yet
  f               force push the branch if it differs from the remote branch
  F               force push every shown branch that differs from its remote branch
  e, i or Enter   edit the body; t edits the title
  l               focus the diff
  D               hide or show the diff panel
  J/K, ^d/^u, ^f/^b   scroll the diff; ]f/[f jump between files
  r / R           reload the diff and PR status of one / all PRs
  b               open the PR in the browser
  w or ^s         save the JSON file
  L               show the log
  q               quit

Diff
  j/k, ^d/^u, ^f/^b, g/G   scroll; PgUp/PgDn scroll by one page
  ]f/[f                    next/previous file
  /                        find text; Enter keeps the search, Esc cancels it
                           lowercase text ignores case
  n/N                      next/previous match
  Esc                      clear the search, or go back to the list
  h or q                   back to the list
  D                        hide the diff panel

Editor (vim keys from edtui)
  i a o O A I     insert; Esc returns to normal mode
  r, R            replace one character, or type over text until Esc
  v               visual mode; / searches
  hjkl w b e 0 $ gg G, dd yy p P x u ^r ciw di( . ...
  Esc in normal mode, or :q, returns to the list
  ^w h/j/k        move to the list, body, title or diff
  Tab / S-Tab     cycle the panes in normal mode

Commands (type : anywhere)
  :w  :wq  :x  :q  :q!  :e! (revert this PR's edits)
  :approve  :open  :openall  :push  :pushall  :log  :<n> (go to PR n)
  :diff (hide or show the diff panel)  :filter (open the filter dialog)
  :find <text> (find text in the diff)

Filter dialog
  Tab/S-Tab, j/k, arrows   move between items (j/k type in the text box)
  Space or Enter           toggle a checkbox, or press the button
  Other                    PRs that match no other checkbox
  Clear filters            check every box and clear the text
  Esc, or Enter in the text box   close the dialog

Conflict dialog (you and another process changed the same field)
  m                        keep my value and save it
  t                        take the value in the JSON file
  Esc                      decide later; the edit stays unsaved";

fn draw_popup(f: &mut Frame, app: &mut App) {
    let Some(popup) = &app.popup else { return };
    let area = f.area();
    match popup {
        Popup::ConfirmOpen(indices) => {
            let mut lines = vec![Line::from(format!("Open {} PR(s)?", indices.len())).bold(), Line::raw("")];
            for &idx in indices {
                let rec = app.record(idx);
                let e = &app.entries[idx];
                let target = match &e.diff {
                    DiffSlot::Ready(info, _) => {
                        let r = &info.resolved;
                        format!(
                            "push {} to {}, then open {} ← {} on {}",
                            rec.branch, r.push_remote, r.base, r.head, r.repo
                        )
                    }
                    _ => format!("push {} to {}", rec.branch, rec.push_remote()),
                };
                lines.push(Line::from(format!("• {}", crate::app::editor_text(&e.title))));
                lines.push(Line::styled(format!("  {target}"), Style::new().fg(Color::DarkGray)));
            }
            lines.push(Line::raw(""));
            if app.tools.dry_run {
                lines
                    .push(Line::styled("Dry run: commands are only logged.", Style::new().fg(Color::Yellow)));
            }
            lines.push(Line::from("y to confirm, any other key to cancel"));
            let r = centered(area, 70, 50);
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(pane("Confirm", true)), r);
        }
        Popup::ConfirmPush(targets) => {
            let mut lines =
                vec![Line::from(format!("Force push {} branch(es)?", targets.len())).bold(), Line::raw("")];
            for (idx, expect) in targets {
                let rec = app.record(*idx);
                let e = &app.entries[*idx];
                lines.push(Line::from(format!("• {}", crate::app::editor_text(&e.title))));
                if let (DiffSlot::Ready(info, _), Some(rb)) = (&e.diff, app.remote_branch(*idx)) {
                    let r = &info.resolved;
                    let mut text = format!(
                        "  {} → {}/{}: replace {} with {}",
                        rec.branch,
                        r.push_remote,
                        r.remote_branch,
                        short(expect),
                        short(&rb.local)
                    );
                    if rb.behind > 0 {
                        text.push_str(&format!(", dropping {} remote commit(s)", rb.behind));
                    }
                    lines.push(Line::styled(text, Style::new().fg(Color::DarkGray)));
                }
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                "The push fails if the remote branch has changed since the last refresh.",
                Style::new().fg(Color::DarkGray),
            ));
            if app.tools.dry_run {
                lines
                    .push(Line::styled("Dry run: commands are only logged.", Style::new().fg(Color::Yellow)));
            }
            lines.push(Line::from("y to confirm, any other key to cancel"));
            let r = centered(area, 70, 50);
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(pane("Confirm", true)), r);
        }
        Popup::Filter { item } => {
            let item = *item;
            let f_ = &app.filter;
            let cursor = |it: FilterItem| if it == item { "▸ " } else { "  " };
            let style = |it: FilterItem| {
                if it == item { Style::new().fg(Color::Cyan).bold() } else { Style::new() }
            };
            let check = |it: FilterItem, on: bool, label: &str| {
                let mark = if on { "[x]" } else { "[ ]" };
                Line::styled(format!("{}{mark} {label}", cursor(it)), style(it))
            };
            let text_cursor = if item == FilterItem::Text { "▏" } else { "" };
            let shown = app.visible().len();
            let lines = vec![
                check(FilterItem::Merged, f_.merged, "Merged"),
                check(FilterItem::Opened, f_.opened, "Opened"),
                check(FilterItem::Unpushed, f_.unpushed, "Unpushed"),
                check(FilterItem::LocalDiffs, f_.local_diffs, "Pushed but with local diffs"),
                check(FilterItem::Other, f_.other, "Other"),
                Line::styled(
                    format!("{}Text: {}{text_cursor}", cursor(FilterItem::Text), f_.text),
                    style(FilterItem::Text),
                ),
                Line::styled(
                    format!("{}[ Clear filters ]", cursor(FilterItem::Clear)),
                    style(FilterItem::Clear),
                ),
                Line::raw(""),
                Line::styled(
                    format!("Showing {shown} of {} PRs", app.entries.len()),
                    Style::new().fg(Color::DarkGray),
                ),
                Line::styled(
                    "Tab/j/k move · Space toggle · Enter/Esc close",
                    Style::new().fg(Color::DarkGray),
                ),
            ];
            let w = 50.min(area.width);
            let h = (lines.len() as u16 + 2).min(area.height);
            let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(lines).block(pane("Filter", true)), r);
        }
        Popup::Conflicts { conflicts, pos, .. } => {
            let c = &conflicts[*pos];
            let rec = app.record(c.idx);
            let (mine, theirs) = (c.field.text(rec), c.field.text(&c.theirs));
            // Start at the first line that differs
            let mut start = mine.lines().zip(theirs.lines()).take_while(|(a, b)| a == b).count();
            let mut lines = vec![
                Line::from(format!("{} · {}", rec.key(), c.field.name())).bold(),
                Line::from("You and another process both changed this field."),
            ];
            if mine.lines().eq(theirs.lines()) {
                start = 0;
                lines.push(Line::from("The values only differ in the line breaks at the end."));
            }
            for (title, text, color) in
                [("Mine", &mine, Color::Green), ("In the JSON file", &theirs, Color::Cyan)]
            {
                let from = if start > 0 { format!(" (from line {})", start + 1) } else { String::new() };
                lines.push(Line::raw(""));
                lines.push(Line::from(format!("{title}{from}:")).bold());
                let shown = text.lines().skip(start).take(CONFLICT_LINES);
                lines.extend(shown.map(|l| Line::styled(format!("  {l}"), Style::new().fg(color))));
                let more = text.lines().count().saturating_sub(start + CONFLICT_LINES);
                if more > 0 {
                    lines.push(Line::from(format!("  … {more} more line(s)")).dark_gray());
                } else if text.lines().count() <= start {
                    lines.push(Line::from("  (no more text)").dark_gray());
                }
            }
            let r = centered(area, 70, 60);
            f.render_widget(Clear, r);
            let title = format!("Conflict {} of {}", pos + 1, conflicts.len());
            let block = pane(&title, true).title_bottom(" m: keep mine · t: take the file's · Esc: later ");
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), r);
        }
        Popup::Quit => {
            let r = centered(area, 50, 20);
            f.render_widget(Clear, r);
            let text =
                "You have unsaved changes.\n\ns: save and quit · d: discard and quit · any other key: cancel";
            f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(pane("Quit", true)), r);
        }
        Popup::Log { scroll } => {
            let s = scroll_popup(f, "Log (j/k scroll, Esc close)", &app.log.join("\n"), *scroll);
            app.popup = Some(Popup::Log { scroll: s });
        }
        Popup::Help { scroll } => {
            let s = scroll_popup(f, "Help (j/k scroll, Esc close)", HELP, *scroll);
            app.popup = Some(Popup::Help { scroll: s });
        }
    }
}

/// Draw a scrollable text popup and return the scroll offset clamped to the text.
fn scroll_popup(f: &mut Frame, title: &str, text: &str, scroll: usize) -> usize {
    let r = centered(f.area(), 80, 80);
    f.render_widget(Clear, r);
    let block = pane(title, true);
    let inner_h = block.inner(r).height as usize;
    let total = text.lines().count();
    let scroll = scroll.min(total.saturating_sub(inner_h));
    f.render_widget(Paragraph::new(text.to_string()).block(block).scroll((scroll as u16, 0)), r);
    scroll
}

mod common;

use std::time::{Duration, Instant};

use common::Fixture;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use edtui::EditorMode;
use gh_pr_maker::app::{App, DiffSlot, Filter, FilterItem, Focus, Popup, editor_text};
use gh_pr_maker::ops::RemoteState;
use gh_pr_maker::schema::{OpenedPr, PrFile, PrRecord};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn press(app: &mut App, code: KeyCode) {
    app.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn ctrl(app: &mut App, c: char) {
    app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)));
}

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '\x1b' => KeyCode::Esc,
            c => KeyCode::Char(c),
        };
        press(app, code);
    }
}

fn wait(app: &mut App, what: &str, cond: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !cond(app) {
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}; log: {:?}", app.log);
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn start(fx: &Fixture) -> App {
    let path = fx.write_file(fx.record());
    let file = PrFile::load(&path).unwrap();
    let mut app = App::new(path, file, fx.tools.clone());
    wait(&mut app, "the diff", |a| matches!(a.entries[0].diff, DiffSlot::Ready(..)));
    app
}

fn render(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();
    term.draw(|f| gh_pr_maker::ui::draw(f, app)).unwrap();
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn vim_editing_and_saving() {
    let fx = Fixture::new();
    let mut app = start(&fx);

    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Body);
    // delete the first line, append a line at the end, and save with :w
    keys(&mut app, "ggddGoAdded line\x1b:w\n");
    assert_eq!(editor_text(&app.entries[0].body), "line 2\n\nAdded line");
    assert!(!app.is_dirty());
    let saved = PrFile::load(&app.path).unwrap();
    assert_eq!(saved.prs[0].body, "line 2\n\nAdded line");

    // undo, yank and paste work through edtui
    keys(&mut app, "u");
    assert_eq!(editor_text(&app.entries[0].body), "line 2\n");
    keys(&mut app, "ggyyp");
    assert_eq!(editor_text(&app.entries[0].body), "line 2\nline 2\n");
    assert!(app.is_dirty());

    // the title is a single line, and Enter moves on to the body
    ctrl(&mut app, 'w');
    keys(&mut app, "k");
    assert_eq!(app.focus, Focus::Title);
    keys(&mut app, "A!\n");
    assert_eq!(app.focus, Focus::Body);
    assert_eq!(editor_text(&app.entries[0].title), "Fix a!");

    // :e! reverts the unsaved edits, and :q leaves the editor
    keys(&mut app, ":e!\n");
    assert_eq!(editor_text(&app.entries[0].title), "Fix a");
    assert_eq!(editor_text(&app.entries[0].body), "line 2\n\nAdded line");
    keys(&mut app, ":q\n");
    assert_eq!(app.focus, Focus::List);
    assert!(!app.quit);
}

#[test]
fn approve_and_open() {
    let fx = Fixture::new();
    let mut app = start(&fx);

    // opening needs approval first
    keys(&mut app, "o");
    assert!(app.popup.is_none());
    assert!(app.message.as_ref().unwrap().1);

    keys(&mut app, "tA more\x1b\x1ba");
    assert!(app.record(0).approved);
    keys(&mut app, "o");
    assert!(matches!(app.popup, Some(Popup::ConfirmOpen(_))));
    let screen = render(&mut app);
    assert!(screen.contains("Open 1 PR(s)?"), "{screen}");
    keys(&mut app, "y");
    wait(&mut app, "the PR", |a| a.record(0).pr.is_some());
    wait(&mut app, "the PR status", |a| a.entries[0].status.is_some());

    let saved = PrFile::load(&app.path).unwrap();
    let pr = saved.prs[0].pr.as_ref().unwrap();
    assert_eq!(pr.number, 17);
    assert!(saved.prs[0].approved);
    assert_eq!(saved.prs[0].title, "Fix a more");
    assert!(fx.gh_log().contains("--title Fix a more"));
    assert!(fx.remote_has_fix());

    let screen = render(&mut app);
    assert!(screen.contains("#17 OPEN"), "{screen}");
    assert!(screen.contains("mergeable · review required"), "{screen}");

    // a second open is refused
    keys(&mut app, "O");
    assert!(app.popup.is_none());
    assert_eq!(fx.gh_log().matches("pr create").count(), 1);
}

#[test]
fn layout_and_diff_navigation() {
    let fx = Fixture::new();
    let mut app = start(&fx);
    let screen = render(&mut app);
    for want in [
        "PRs 1/1",
        "Diff · o/r · main ← me:fix",
        "1 commit(s):",
        "+new",
        "Title",
        "Body",
        "Body line 1",
        "not opened",
    ] {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }

    keys(&mut app, "l");
    assert_eq!(app.focus, Focus::Diff);
    keys(&mut app, "]f");
    let DiffSlot::Ready(_, view) = &app.entries[0].diff else { panic!() };
    assert_eq!(Some(app.entries[0].diff_scroll), view.file_starts.first().copied());
    keys(&mut app, "gq");
    assert_eq!(app.entries[0].diff_scroll, 0);
    assert_eq!(app.focus, Focus::List);
}

#[test]
fn quit_prompts_on_unsaved_changes() {
    let fx = Fixture::new();
    let mut app = start(&fx);
    keys(&mut app, "aq");
    assert!(matches!(app.popup, Some(Popup::Quit)));
    keys(&mut app, "x");
    assert!(!app.quit && app.popup.is_none());
    keys(&mut app, "qs");
    assert!(app.quit);
    assert!(PrFile::load(&app.path).unwrap().prs[0].approved);
}

#[test]
fn dry_run_does_not_record_a_pr() {
    let fx = Fixture::new();
    let path = fx.write_file(fx.record());
    let file = PrFile::load(&path).unwrap();
    let tools = gh_pr_maker::cmd::Tools { dry_run: true, ..fx.tools.clone() };
    let mut app = App::new(path, file, tools);
    keys(&mut app, "aoy");
    wait(&mut app, "the dry run", |a| a.log.iter().any(|l| l.contains("dry run done")));
    assert!(app.record(0).pr.is_none());
    assert!(!fx.remote_has_fix());
}

#[test]
fn toggle_diff_panel() {
    let fx = Fixture::new();
    let mut app = start(&fx);

    // hiding the diff panel moves the focus from the diff to the list
    keys(&mut app, "lD");
    assert!(!app.show_diff);
    assert_eq!(app.focus, Focus::List);
    let screen = render(&mut app);
    assert!(!screen.contains("Diff · o/r"), "{screen}");
    assert!(!screen.contains("+new"), "{screen}");
    assert!(screen.contains("[diff hidden]"), "{screen}");
    assert!(screen.contains("Body line 1"), "{screen}");

    // the Tab order and the diff keys skip the hidden diff panel
    keys(&mut app, "l");
    assert_eq!(app.focus, Focus::List);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::Title);
    ctrl(&mut app, 'w');
    keys(&mut app, "k");
    assert_eq!(app.focus, Focus::Title);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.focus, Focus::List);
    keys(&mut app, "J");
    assert_eq!(app.entries[0].diff_scroll, 0);

    // :diff works from the editor and shows the diff panel again
    keys(&mut app, "e:diff\n");
    assert!(app.show_diff);
    assert_eq!(app.focus, Focus::Body);
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.focus, Focus::Diff);
    let screen = render(&mut app);
    assert!(screen.contains("Diff · o/r") && screen.contains("+new"), "{screen}");
}

#[test]
fn force_push_differing_branch() {
    let fx = Fixture::new();
    let mut app = start(&fx);
    // the branch is not pushed yet, so there is nothing to push
    keys(&mut app, "f");
    assert!(app.popup.is_none());
    assert!(app.message.as_ref().unwrap().0.contains("opening the PR pushes it"));

    fx.diverge();
    keys(&mut app, "r");
    wait(&mut app, "the remote state", |a| {
        a.remote_branch(0).is_some_and(|rb| rb.state() == RemoteState::Differs)
    });
    let screen = render(&mut app);
    assert!(screen.contains("± differs"), "{screen}");
    assert!(screen.contains("origin/fix: differs"), "{screen}");

    keys(&mut app, "F");
    assert!(matches!(app.popup, Some(Popup::ConfirmPush(_))));
    let screen = render(&mut app);
    assert!(screen.contains("Force push 1 branch(es)?"), "{screen}");
    assert!(screen.contains("dropping 1 remote commit(s)"), "{screen}");
    keys(&mut app, "y");
    wait(&mut app, "the push", |a| a.remote_branch(0).is_some_and(|rb| rb.state() == RemoteState::UpToDate));
    assert_eq!(Fixture::sha(&fx.remote, "fix"), Fixture::sha(&fx.work, "fix"));
    assert!(render(&mut app).contains("origin/fix: up to date"));

    keys(&mut app, ":push\n");
    assert!(app.popup.is_none());
    assert!(app.message.as_ref().unwrap().0.contains("up to date"));
}

#[test]
fn filter_dialog() {
    let fx = Fixture::new();
    // PR 1 is not pushed, PR 2 is open and differs from its remote branch, PR 3 is merged and its branch is
    // deleted, and PR 4 is pushed without a PR
    fx.branch("loop", true);
    common::git(&fx.work, &["checkout", "-q", "loop"]);
    common::git(&fx.work, &["commit", "-q", "--amend", "-m", "loop 2"]);
    common::git(&fx.work, &["checkout", "-q", "main"]);
    fx.branch("done", false);
    fx.branch("up", true);
    let pr = |n: u64| {
        Some(OpenedPr { number: n, url: format!("https://github.com/o/r/pull/{n}"), ..Default::default() })
    };
    let recs = vec![
        fx.record(),
        PrRecord {
            branch: "loop".into(),
            title: "Tweak loops".into(),
            head: Some("me:loop".into()),
            pr: pr(17),
            ..fx.record()
        },
        PrRecord {
            branch: "done".into(),
            title: "Finish it".into(),
            head: Some("me:done".into()),
            pr: pr(18),
            ..fx.record()
        },
        PrRecord {
            branch: "up".into(),
            title: "Up to date".into(),
            head: Some("me:up".into()),
            ..fx.record()
        },
    ];
    let path = fx.write_records(recs);
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    wait(&mut app, "the diffs and statuses", |a| {
        (0..4).all(|i| a.remote_branch(i).is_some()) && a.entries[1].status.is_some() && a.is_merged(2)
    });
    assert!(!app.filter.is_active());
    assert_eq!(app.visible(), vec![0, 1, 2, 3]);

    keys(&mut app, "/ ");
    assert!(matches!(app.popup, Some(Popup::Filter { item: FilterItem::Merged })));
    assert_eq!(app.visible(), vec![0, 1, 3]);
    let screen = render(&mut app);
    for want in ["[ ] Merged", "[x] Opened", "Pushed but with local diffs", "[x] Other", "Showing 3 of 4 PRs"]
    {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }
    // PR 2 is still shown as a PR with local diffs
    keys(&mut app, "j ");
    assert_eq!(app.visible(), vec![0, 1, 3]);
    // the merged PR without a remote branch is not unpushed
    keys(&mut app, "j ");
    assert_eq!(app.visible(), vec![1, 3]);
    keys(&mut app, "j ");
    assert_eq!((app.visible(), app.selected), (vec![3], 3));
    keys(&mut app, "j ");
    assert!(app.visible().is_empty() && !app.has_selection());
    assert_eq!(app.filter.describe(), "no kinds");
    keys(&mut app, "kk ");
    assert_eq!((app.visible(), app.selected), (vec![0], 0));
    keys(&mut app, "kk ");
    assert_eq!(app.visible(), vec![0, 2]);
    assert_eq!(app.filter.describe(), "merged, unpushed");

    // Clear filters checks every box
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::Enter);
    assert!(!app.filter.is_active());
    assert_eq!(app.visible(), vec![0, 1, 2, 3]);

    // the text matches titles and branches, ignoring case
    press(&mut app, KeyCode::BackTab);
    keys(&mut app, "FINISH");
    assert_eq!(app.visible(), vec![2]);
    ctrl(&mut app, 'u');
    keys(&mut app, "done");
    assert_eq!(app.visible(), vec![2]);
    press(&mut app, KeyCode::Esc);
    assert!(app.popup.is_none());
    let screen = render(&mut app);
    for want in ["PRs 1/1 (of 4)", "filter: \"done\"", "[filtered]", "Finish it"] {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }

    // with nothing matching, no PR is selected
    keys(&mut app, "/");
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::BackTab);
    keys(&mut app, "zzz");
    press(&mut app, KeyCode::Esc);
    assert!(app.visible().is_empty() && !app.has_selection());
    keys(&mut app, "a");
    assert!(app.message.as_ref().unwrap().0.contains("no PR matches the filter"));
    assert!(app.file.prs.iter().all(|r| !r.approved));
    let screen = render(&mut app);
    assert!(screen.contains("No PRs match the filter."), "{screen}");

    // Clear filters is the last item
    keys(&mut app, "/");
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::Enter);
    assert!(!app.filter.is_active());
    assert_eq!(app.visible(), vec![0, 1, 2, 3]);
    assert!(app.has_selection());

    // batch keys and :N only reach the PRs that are shown
    press(&mut app, KeyCode::Up);
    keys(&mut app, "fix\x1b");
    assert_eq!((app.visible(), app.selected), (vec![0], 0));
    keys(&mut app, "F");
    assert!(app.popup.is_none());
    keys(&mut app, ":2\n");
    assert!(app.message.as_ref().unwrap().0.contains("PR 2 is hidden by the filter"));
    keys(&mut app, ":filter\n");
    press(&mut app, KeyCode::BackTab);
    keys(&mut app, " \x1b");
    keys(&mut app, "F");
    assert!(matches!(&app.popup, Some(Popup::ConfirmPush(t)) if t.len() == 1 && t[0].0 == 1));
}

#[test]
fn merged_prs_are_marked_and_not_refetched() {
    let fx = Fixture::new();
    // PR 1 links PR 18, which is merged. PR 2 does not link a PR, but GitHub has merged PR 19 for its head.
    fx.branch("done", true);
    std::fs::write(
        fx.tmp.path().join("list.json"),
        r#"[{"number":19,"url":"https://github.com/o/r/pull/19","state":"MERGED","mergedAt":"2026-12-14T01:02:03Z","headRepositoryOwner":{"login":"me"}}]"#,
    )
    .unwrap();
    let pr18 = OpenedPr { number: 18, url: "https://github.com/o/r/pull/18".into(), ..Default::default() };
    let recs = vec![
        PrRecord {
            branch: "done".into(),
            title: "Finish it".into(),
            head: Some("me:done".into()),
            pr: Some(pr18),
            ..fx.record()
        },
        fx.record(),
    ];
    let path = fx.write_records(recs);
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    // an unsaved edit must not be written with the merge marks
    keys(&mut app, "tA more\x1b\x1b");
    wait(&mut app, "the merge marks", |a| a.is_merged(0) && a.is_merged(1));
    assert!(app.is_dirty());

    let saved = PrFile::load(&path).unwrap();
    assert_eq!(saved.prs[0].title, "Finish it");
    assert_eq!(saved.prs[0].pr.as_ref().unwrap().merged_at.as_deref(), Some("2026-12-15T08:12:03Z"));
    let linked = saved.prs[1].pr.as_ref().unwrap();
    assert_eq!((linked.number, linked.merged_at.as_deref()), (19, Some("2026-12-14T01:02:03Z")));

    // neither a refresh nor a restart fetches the status of merged PRs
    let views = fx.gh_log().matches("pr view").count();
    keys(&mut app, "R");
    wait(&mut app, "the reload", |a| (0..2).all(|i| matches!(a.entries[i].diff, DiffSlot::Ready(..))));
    keys(&mut app, ":q!\n");
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    wait(&mut app, "the diffs", |a| (0..2).all(|i| matches!(a.entries[i].diff, DiffSlot::Ready(..))));
    assert_eq!(fx.gh_log().matches("pr view").count(), views);

    let screen = render(&mut app);
    assert!(screen.contains("#18 MERGED") && screen.contains("#19 MERGED"), "{screen}");
    assert!(screen.contains("PR #18 merged 2026-12-15 https://github.com/o/r/pull/18"), "{screen}");
    // the branch of PR 2 is not pushed, but PR 2 is only merged
    app.filter =
        Filter { merged: false, opened: false, local_diffs: false, other: false, ..Filter::default() };
    assert!((0..2).all(|i| !app.matches_filter(i)));
    app.filter = Filter { merged: true, unpushed: false, ..app.filter.clone() };
    assert_eq!(app.visible(), vec![0, 1]);
}

#[test]
fn page_keys_move_the_selection() {
    let fx = Fixture::new();
    let recs = (1..=50).map(|n| PrRecord { title: format!("PR number {n:02}"), ..fx.record() }).collect();
    let path = fx.write_records(recs);
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    wait(&mut app, "the diffs", |a| a.entries.iter().all(|e| matches!(e.diff, DiffSlot::Ready(..))));
    render(&mut app);
    let page = app.list_page;
    assert!(page > 2 && page < 25);

    press(&mut app, KeyCode::PageDown);
    assert_eq!((app.selected, app.entries[0].diff_scroll), (page, 0));
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.selected, 0);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.selected, 0);
    for _ in 0..50 {
        press(&mut app, KeyCode::PageDown);
    }
    assert_eq!(app.selected, 49);

    // the list only scrolls when the selection leaves the screen
    render(&mut app);
    assert_eq!(app.list_offset, 50 - page);
    keys(&mut app, "k");
    let screen = render(&mut app);
    assert_eq!(app.list_offset, 50 - page);
    assert!(screen.contains("PR number 50"), "{screen}");
    press(&mut app, KeyCode::PageUp);
    render(&mut app);
    assert_eq!(app.list_offset, 48 - page);

    // a filter that leaves less than one page of PRs scrolls the list back to the top
    keys(&mut app, "/");
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::BackTab);
    keys(&mut app, "number 4\x1b");
    let screen = render(&mut app);
    assert_eq!((app.visible().len(), app.list_offset), (10, 0));
    assert!(screen.contains("PR number 40"), "{screen}");
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.selected, 48);

    // the page keys scroll the diff when the diff has the focus
    keys(&mut app, "l");
    app.diff_height = 2;
    press(&mut app, KeyCode::PageDown);
    assert_eq!((app.selected, app.entries[48].diff_scroll), (48, 2));
    press(&mut app, KeyCode::PageUp);
    assert_eq!((app.selected, app.entries[48].diff_scroll), (48, 0));
}

#[test]
fn find_in_diff() {
    let fx = Fixture::new();
    let mut text: String = (1..=80).map(|n| format!("line {n}\n")).collect();
    text.push_str(&format!("{}Needle at the end\n", "x".repeat(200)));
    common::git(&fx.work, &["checkout", "-q", "fix"]);
    std::fs::write(fx.work.join("long.txt"), text).unwrap();
    common::git(&fx.work, &["add", "."]);
    common::git(&fx.work, &["commit", "-q", "-m", "long"]);
    common::git(&fx.work, &["checkout", "-q", "main"]);
    let path = fx.write_records(vec![fx.record(), fx.record()]);
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    wait(&mut app, "the diffs", |a| a.entries.iter().all(|e| matches!(e.diff, DiffSlot::Ready(..))));
    render(&mut app);

    // Esc restores the scroll position
    keys(&mut app, "ljj/+line 7");
    assert!(app.is_typing_find() && app.entries[0].diff_scroll > 2);
    let screen = render(&mut app);
    for want in ["/+line 7", "find: \"+line 7\" 1/11"] {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }
    keys(&mut app, "\x1b");
    assert_eq!((app.entries[0].diff_scroll, app.find.as_str(), app.focus), (2, "", Focus::Diff));

    // n and N wrap around
    keys(&mut app, "/+line 7\n");
    assert!(!app.is_typing_find());
    let current = |a: &App| a.entries[0].found.current;
    keys(&mut app, "N");
    assert_eq!(current(&app), Some(10));
    keys(&mut app, "n");
    assert_eq!(current(&app), Some(0));
    keys(&mut app, "n");
    assert_eq!(current(&app), Some(1));
    // after scrolling away, n starts from the top of the screen
    keys(&mut app, "gn");
    assert_eq!(current(&app), Some(0));

    // the search stays active for the next PR, and Esc clears it before leaving the diff
    keys(&mut app, "hj");
    let screen = render(&mut app);
    assert!(screen.contains("find: \"+line 7\" 11 matches"), "{screen}");
    keys(&mut app, "l\x1b");
    assert_eq!((app.find.as_str(), app.focus), ("", Focus::Diff));
    keys(&mut app, "n");
    assert!(app.message.as_ref().unwrap().0.contains("no search is active"));
    keys(&mut app, "\x1b");
    assert_eq!(app.focus, Focus::List);

    // :find shows the diff panel and shifts long lines
    keys(&mut app, "D:find Needle\n");
    assert!(app.show_diff && app.focus == Focus::Diff);
    let screen = render(&mut app);
    for want in ["Needle at", "find: \"Needle\" 1/1"] {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }
    keys(&mut app, ":find NEEDLE\n");
    assert!(app.message.as_ref().unwrap().0.contains("no matches for \"NEEDLE\""));
    assert!(render(&mut app).contains("find: \"NEEDLE\" no matches"));
    keys(&mut app, "/");
    assert!(app.message.is_none());
    app.on_event(Event::Paste("needle\nmore".into()));
    assert_eq!((app.find.as_str(), app.entries[1].found.current), ("needle", Some(0)));
}

#[test]
fn tab_only_leaves_the_editor_in_normal_mode() {
    let fx = Fixture::new();
    for cmd in ["i", "A", "cw", "R", "v", "/", "r", "d", "ci", "f", "g"] {
        for tab in [KeyCode::Tab, KeyCode::BackTab] {
            let mut app = start(&fx);
            keys(&mut app, "e");
            keys(&mut app, cmd);
            press(&mut app, tab);
            assert_eq!(app.focus, Focus::Body, "{tab:?} after {cmd}");
        }
    }

    // Esc cancels a command in progress, and `f:` finds a colon
    let mut app = start(&fx);
    keys(&mut app, "ed\x1b");
    assert_eq!((app.focus, app.entries[0].body.mode), (Focus::Body, EditorMode::Normal));
    keys(&mut app, "ggOab:c\x1b0f:x");
    assert!(app.cmdline.is_none());
    assert_eq!(editor_text(&app.entries[0].body), "abc\nBody line 1\nline 2\n");

    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::List);
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.focus, Focus::Title);
}

#[test]
fn replace_keys() {
    let fx = Fixture::new();
    let mut app = start(&fx);
    let body = |a: &App| editor_text(&a.entries[0].body);

    // `r` replaces one character, `.` repeats it, and `u` reverts it
    keys(&mut app, "eggrX");
    assert_eq!(body(&app), "Xody line 1\nline 2\n");
    keys(&mut app, "ll.");
    assert_eq!(body(&app), "XoXy line 1\nline 2\n");
    keys(&mut app, "uu");
    assert_eq!(body(&app), "Body line 1\nline 2\n");
    keys(&mut app, "r\x1b");
    assert_eq!((app.focus, body(&app).as_str()), (Focus::Body, "Body line 1\nline 2\n"));

    // `R` types over the text and adds text at the end of the line
    keys(&mut app, "gg0R");
    assert!(app.is_replacing() && render(&mut app).contains("REPLACE"));
    keys(&mut app, "abc");
    press(&mut app, KeyCode::Tab);
    assert_eq!(body(&app), "abc\t line 1\nline 2\n");
    keys(&mut app, "56789012");
    assert_eq!(body(&app), "abc\t56789012\nline 2\n");
    for _ in 0..10 {
        press(&mut app, KeyCode::Backspace);
    }
    assert_eq!(body(&app), "abdy line 1\nline 2\n");
    // Backspace joins the lines again after a line break
    keys(&mut app, "\nz");
    assert_eq!(body(&app), "ab\nzy line 1\nline 2\n");
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(body(&app), "abdy line 1\nline 2\n");
    app.on_event(Event::Paste("XY".into()));
    assert_eq!(body(&app), "abXY line 1\nline 2\n");
    keys(&mut app, "\x1b");
    assert!(!app.is_replacing());
    assert_eq!((app.focus, app.entries[0].body.mode), (Focus::Body, EditorMode::Normal));
    assert_eq!(app.entries[0].body.cursor.col, 3);

    // `u` reverts everything typed in replace mode, and `R` works in an empty body
    keys(&mut app, "ggddddddRQ\nW\x1b");
    assert_eq!(body(&app), "Q\nW");
    keys(&mut app, "ggRab\x1bu");
    assert_eq!(body(&app), "Q\nW");

    // Enter in the title moves on to the body
    keys(&mut app, "\x1btRMix\n");
    assert_eq!((app.focus, app.is_replacing()), (Focus::Body, false));
    assert_eq!(editor_text(&app.entries[0].title), "Mix a");
}

/// Change the JSON file like another process does.
fn change_file(app: &App, change: impl FnOnce(&mut serde_json::Value)) {
    let mut v = read_json(app);
    change(&mut v);
    std::fs::write(&app.path, v.to_string()).unwrap();
}

fn read_json(app: &App) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(&app.path).unwrap()).unwrap()
}

fn message(app: &App) -> &str {
    app.message.as_ref().map_or("", |m| &m.0)
}

/// Two records, `fix` and `loop`, with loaded diffs.
fn start_two(fx: &Fixture) -> App {
    fx.branch("loop", false);
    let second = PrRecord {
        branch: "loop".into(),
        title: "Tweak loops".into(),
        head: Some("me:loop".into()),
        ..fx.record()
    };
    let path = fx.write_records(vec![fx.record(), second]);
    let mut app = App::new(path.clone(), PrFile::load(&path).unwrap(), fx.tools.clone());
    wait(&mut app, "the diffs", |a| a.entries.iter().all(|e| matches!(e.diff, DiffSlot::Ready(..))));
    app
}

#[test]
fn saving_keeps_the_changes_of_other_processes() {
    let fx = Fixture::new();
    let mut app = start_two(&fx);
    // another process reorders the records, adds one, and changes fields that the user does not touch
    keys(&mut app, "tA!\x1b\x1ba");
    change_file(&app, |v| {
        v["note"] = "new".into();
        let prs = v["prs"].as_array_mut().unwrap();
        prs[0]["body"] = "Their body".into();
        prs[0]["jira"] = "X-1".into();
        prs[1]["title"] = "Their title".into();
        prs.swap(0, 1);
        prs.insert(0, serde_json::json!({"dir": "work", "branch": "new", "title": "New"}));
    });
    let mut want = read_json(&app);
    want["prs"][2]["title"] = "Fix a!".into();
    want["prs"][2]["approved"] = true.into();
    keys(&mut app, "w");
    assert!(message(&app).starts_with("saved"), "{}", message(&app));
    assert_eq!(read_json(&app), want);
    assert!(!app.is_dirty());
    // the save loads the fields that the user did not touch
    assert_eq!(editor_text(&app.entries[0].body), "Their body");
    assert_eq!(editor_text(&app.entries[1].title), "Their title");

    // without edits, a save does not write the file
    let text = std::fs::read_to_string(&app.path).unwrap() + "\n\n";
    std::fs::write(&app.path, &text).unwrap();
    keys(&mut app, "w");
    assert_eq!(message(&app), "nothing to save");
    assert_eq!(std::fs::read_to_string(&app.path).unwrap(), text);
}

#[test]
fn conflicts_ask_the_user() {
    let fx = Fixture::new();
    let mut app = start_two(&fx);
    let conflict = |app: &mut App| {
        keys(app, "ggtA mine\x1b\x1bjtA mine\x1b\x1bk");
        change_file(app, |v| {
            v["prs"][0]["title"] = "Theirs 1".into();
            v["prs"][1]["title"] = "Theirs 2".into();
        });
    };
    conflict(&mut app);
    // the approval does not conflict, so we save it
    keys(&mut app, "a:wq\n");
    assert!(!app.quit);
    assert_eq!(read_json(&app)["prs"][0]["approved"], true);
    assert_eq!(read_json(&app)["prs"][0]["title"], "Theirs 1");
    let screen = render(&mut app);
    for want in ["Conflict 1 of 2", "Fix a mine", "Theirs 1", "m: keep mine"] {
        assert!(screen.contains(want), "missing {want:?} in\n{screen}");
    }
    // keep our first title, and take their second title
    keys(&mut app, "xmt");
    assert!(app.popup.is_none() && !app.is_dirty());
    assert_eq!(read_json(&app)["prs"][0]["title"], "Fix a mine");
    assert_eq!(read_json(&app)["prs"][1]["title"], "Theirs 2");
    assert_eq!(editor_text(&app.entries[1].title), "Theirs 2");

    // Esc leaves the edit unsaved, and keeping the other edit does not ask again
    conflict(&mut app);
    keys(&mut app, "w\x1bm");
    assert!(app.popup.is_none() && app.is_dirty());
    assert_eq!(read_json(&app)["prs"][0]["title"], "Theirs 1");
    assert_eq!(read_json(&app)["prs"][1]["title"], "Theirs 2 mine");
    // a PR with a conflict does not open
    keys(&mut app, "oy");
    assert!(matches!(&app.popup, Some(Popup::Conflicts { conflicts, .. }) if conflicts.len() == 1));
    assert!(app.entries[0].busy.is_none());
    // :e! drops our edit, and the next check loads their title
    keys(&mut app, "\x1b:e!\n");
    app.check_file();
    assert_eq!((editor_text(&app.entries[0].title).as_str(), app.is_dirty()), ("Theirs 1", false));
}

#[test]
fn file_changes_load_live() {
    let fx = Fixture::new();
    let mut app = start_two(&fx);
    keys(&mut app, "jtA mine\x1b\x1bk");
    // the periodic check loads the new title, and the edit of the second title stays unsaved
    change_file(&app, |v| v["prs"][0]["title"] = "Theirs".into());
    wait(&mut app, "the new title", |a| editor_text(&a.entries[0].title) == "Theirs");
    assert!(message(&app).contains("loaded changes to 1 PR(s)"), "{}", message(&app));
    assert_eq!(editor_text(&app.entries[1].title), "Tweak loops mine");
    assert_eq!(read_json(&app)["prs"][1]["title"], "Tweak loops");

    // the body does not change while the user is in insert mode
    keys(&mut app, "ei");
    change_file(&app, |v| v["prs"][0]["body"] = "Their body".into());
    app.check_file();
    assert_eq!(editor_text(&app.entries[0].body), "Body line 1\nline 2\n");
    keys(&mut app, "\x1b");
    app.check_file();
    assert_eq!(editor_text(&app.entries[0].body), "Their body");
    keys(&mut app, "\x1b");

    // another branch reloads the diff, and a linked PR loads its status
    change_file(&app, |v| {
        v["prs"][0]["base"] = "fix".into();
        v["prs"][0]["pr"] = serde_json::json!({"number": 17, "url": "https://github.com/o/r/pull/17"});
    });
    app.check_file();
    wait(&mut app, "the status", |a| a.entries[0].status.is_some());
    assert_eq!(app.record(0).pr.as_ref().unwrap().number, 17);
    wait(&mut app, "the diff", |a| !matches!(a.entries[0].diff, DiffSlot::Loading));
}

#[test]
fn unusable_files_keep_the_edits() {
    let fx = Fixture::new();
    let mut app = start_two(&fx);
    let good = std::fs::read_to_string(&app.path).unwrap();
    keys(&mut app, "tA!\x1b\x1b");
    std::fs::write(&app.path, &good[..good.len() / 2]).unwrap();
    // we only report a broken file if it is still broken at the next check
    app.check_file();
    assert!(!message(&app).contains("parsing"));
    app.check_file();
    assert!(message(&app).contains("parsing"));
    keys(&mut app, "w");
    assert!(message(&app).contains("save failed") && app.is_dirty());
    assert_eq!(std::fs::read_to_string(&app.path).unwrap(), good[..good.len() / 2]);

    // a removed record keeps its edits, and the other record is still saved
    std::fs::write(&app.path, &good).unwrap();
    change_file(&app, |v| drop(v["prs"].as_array_mut().unwrap().remove(0)));
    keys(&mut app, "ajak");
    keys(&mut app, "w");
    assert!(message(&app).contains("no longer in the JSON file") && app.is_dirty());
    assert_eq!(read_json(&app)["prs"].as_array().unwrap().len(), 1);
    assert_eq!(read_json(&app)["prs"][0]["approved"], true);
    keys(&mut app, "oy");
    assert!(message(&app).contains("not opened") && app.entries[0].busy.is_none());

    // a save writes a deleted file again
    std::fs::remove_file(&app.path).unwrap();
    keys(&mut app, "w");
    assert!(!app.is_dirty());
    assert_eq!(read_json(&app)["prs"][0]["title"], "Fix a!");
    assert_eq!(read_json(&app)["prs"][1]["title"], "Tweak loops");
}

#[test]
fn opening_uses_and_keeps_the_changes_of_other_processes() {
    let fx = Fixture::new();
    let mut app = start_two(&fx);
    keys(&mut app, "ao");
    change_file(&app, |v| v["prs"][0]["title"] = "Theirs".into());
    keys(&mut app, "y");
    // an edit during the open stays unsaved
    keys(&mut app, "jtA mine\x1b\x1b");
    change_file(&app, |v| v["prs"][1]["body"] = "Their body".into());
    wait(&mut app, "the PR", |a| a.record(0).pr.is_some());
    assert!(fx.gh_log().contains("--title Theirs"), "{}", fx.gh_log());
    let v = read_json(&app);
    assert_eq!(v["prs"][0]["pr"]["number"], 17);
    assert_eq!((&v["prs"][1]["body"], &v["prs"][1]["title"]), (&"Their body".into(), &"Tweak loops".into()));
    assert!(app.is_dirty());

    // another process withdraws the approval while the confirm dialog is open
    keys(&mut app, "awo");
    assert_eq!(read_json(&app)["prs"][1]["approved"], true);
    assert!(matches!(&app.popup, Some(Popup::ConfirmOpen(t)) if t == &[1]));
    change_file(&app, |v| v["prs"][1]["approved"] = false.into());
    keys(&mut app, "y");
    assert!(message(&app).contains("no longer approves it"), "{}", message(&app));
    assert!(app.entries[1].busy.is_none());
}

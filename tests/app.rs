mod common;

use std::time::{Duration, Instant};

use common::Fixture;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use gh_pr_maker::app::{App, DiffSlot, Focus, Popup, editor_text};
use gh_pr_maker::ops::RemoteState;
use gh_pr_maker::schema::PrFile;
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

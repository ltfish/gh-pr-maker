# gh-pr-maker

gh-pr-maker reads a JSON file of proposed pull requests, lets you review the diff and edit the title and body of
each PR with vim keys, and opens the PRs that you approve on GitHub. It shows the state, checks, and review
status of each opened PR.

SCHEMA.md describes the JSON file. `example.json` is a starting point.

## REQUIREMENTS

- Rust 1.88 or later to build.
- `git`, and the GitHub CLI `gh`, logged in with `gh auth login`.

## USAGE

```
cargo install --path .
gh-pr-maker prs.json              # review, edit, and open PRs
gh-pr-maker --dry-run prs.json    # log the push and `gh pr create` commands instead of running them
gh-pr-maker validate prs.json     # check the file and print the resolved repo/base/head of every record
```

Set `GH_PR_MAKER_GH` or `GH_PR_MAKER_GIT` to use a different `gh` or `git` binary.

## LAYOUT

```
┌ PRs ──────────┐┌ Diff · repo · base ← head ──────────┐
│✓ Fix a        ││PR #17 OPEN ✓ · checks 3 passed ...  │
│  #17 OPEN ✓   ││3 commit(s): ...                     │
│· Add b        ││diff --git ...                       │
│  not opened   │└─────────────────────────────────────┘
│               │┌ Title ──────────────────────────────┐
│               │└─────────────────────────────────────┘
│               │┌ Body ─────────────────────── NORMAL ┐
│               ││                                     │
└───────────────┘└─────────────────────────────────────┘
```

The left pane lists the PRs. `✓` marks an approved PR and `*` marks unsaved edits. The second line shows the PR
state, failing (`✗`) and pending (`●`) checks, and the review decision, followed by `↑N` when the local branch
has `N` new commits to push, or `± differs` when the local branch differs from the remote branch.
gh-pr-maker refreshes the status every 60 seconds, except for merged PRs, which gh-pr-maker marks in the JSON file
with `pr.merged_at` and does not fetch again (see [SCHEMA.md](SCHEMA.md)).

The diff panel shows the state of the remote branch, such as `origin/fix: up to date at 1a2b3c4`.

## KEYS

Press `?` in the program for the full list.

*List*.

| Key | Action |
|---|---|
| `j` / `k`, `g` / `G` | Move the selection. |
| PageUp / PageDown | Move the selection by one page. |
| `/` | Filter the list (see below). |
| `a` or Space | Approve or unapprove the PR. |
| `o` | Open the selected approved PR. |
| `O` | Open every shown approved PR that is not open yet. |
| `f` | Force push the selected branch if it differs from its remote branch. |
| `F` | Force push every shown branch that differs from its remote branch. |
| `e`, `i` or Enter | Edit the body. `t` edits the title. |
| `l` | Focus the diff. |
| `D` | Hide or show the diff panel. The editor fills the right side while the diff panel is hidden. |
| `J` / `K`, `Ctrl-d` / `Ctrl-u`, `Ctrl-f` / `Ctrl-b`, `]f` / `[f` | Scroll the diff, or jump between files. |
| `r` / `R` | Reload the diff and status of one PR / all PRs. |
| `b` | Open the PR in the browser. |
| `w` or `Ctrl-s` | Save your edits to the JSON file (see below). |
| `L` | Show the log of git and gh commands. |
| `q` | Quit. gh-pr-maker asks before discarding unsaved changes. |

*Diff*.

| Key | Action |
|---|---|
| `j` / `k`, `Ctrl-d` / `Ctrl-u`, PageUp / PageDown, `g` / `G` | Scroll the diff. |
| `]f` / `[f` | Go to the next or previous file. |
| `/` | Find text in the diff (see below). |
| `n` / `N` | Go to the next or previous match. |
| `Esc` | Clear the search, or return to the list when no search is active. |
| `h` or `q` | Return to the list. |

*Editor*. The title and body editors use the vim keys of [edtui](https://github.com/preiter93/edtui): normal,
insert, visual, and search modes, motions, `d`/`c`/`y` operators, text objects, undo/redo, and `.` repeat.
gh-pr-maker adds `r` and `R`. In replace mode (`R`), Backspace restores the text that you typed over. `.` repeats `r`
but not `R`.

Tab types a tab in insert and replace modes, and only cycles the panes in normal mode. Tab or Esc in the middle of a
command, such as after `d` or `f`, cancels the command.

In normal mode:

| Key | Action |
|---|---|
| `Esc` or `:q` | Return to the list. |
| `Ctrl-w` `h` / `j` / `k` | Move to the list, the body, or the title or diff. |
| Tab / Shift-Tab | Cycle the panes. |

*Commands*. Type `:` in any pane.

| Command | Action |
|---|---|
| `:w` | Save your edits. |
| `:q`, `:wq`, `:x` | Leave the editor, or quit from the list. |
| `:q!` | Quit without saving. |
| `:e!` | Discard the unsaved title and body edits of the selected PR. |
| `:approve`, `:open`, `:openall` | Same as `a`, `o`, and `O`. |
| `:push`, `:pushall` | Same as `f` and `F`. |
| `:diff` | Hide or show the diff panel. |
| `:filter` | Open the filter dialog. |
| `:find <text>` | Find text in the diff of the selected PR. |
| `:N` | Go to PR number `N`. |
| `:log`, `:help` | Show the log or the help. |

## SAVING

Other processes can change the JSON file while gh-pr-maker runs. A save reads the file again and only writes the
fields that changed in gh-pr-maker: `title`, `body`, and `approved` when you edit them, and `pr` when gh-pr-maker
opens, links, or marks a PR. Everything else in the file keeps its value and its order. A save without edits does not
write the file.

gh-pr-maker checks the file every second and loads the changes to the fields that you have not edited. It does not
replace the title or body while you are typing in it. Restart gh-pr-maker to list the records that other processes
added.

*Conflicts*. When you and another process changed the same field of the same PR, a save writes your other edits and
asks about each conflicting field:

| Key | Action |
|---|---|
| `m` | Keep your value and save it. |
| `t` | Take the value in the file. |
| `Esc` | Decide later. Your edit stays unsaved. |

A PR with a conflict does not open.

*Problems with the file*. When the file is not valid JSON, a save fails and your edits stay unsaved. When a record is no
longer in the file, the edits of this record stay unsaved. When the file does not exist, a save writes the whole file.

gh-pr-maker does not lock the file. A change that another process makes in the few milliseconds of a save can be lost.

## FILTERING

Press `/` in the list, or type `:filter`, to open the filter dialog:

```
┏ Filter ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃  [ ] Merged                            ┃
┃▸ [x] Opened                            ┃
┃  [ ] Unpushed                          ┃
┃  [x] Pushed but with local diffs       ┃
┃  [ ] Other                             ┃
┃  Text: loop                            ┃
┃  [ Clear filters ]                     ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

| Checkbox | Shows the PRs that |
|---|---|
| Merged | are merged on GitHub. |
| Opened | are open on GitHub, including drafts. |
| Unpushed | do not have a PR on GitHub, and have a branch that does not exist on the push remote. |
| Pushed but with local diffs | are not merged, and have a local branch that is ahead of or differs from its remote branch. |
| Other | do not match any other checkbox, such as up-to-date branches without a PR, closed PRs, and PRs whose GitHub status or remote branch has not loaded yet. |

Every checkbox is checked when gpm starts, so the list shows every PR. A merged PR only matches `Merged`, even when
GitHub has deleted its branch. An open PR can match both `Opened` and `Pushed but with local diffs`.

The list shows the PRs that match any checked box, and whose title or branch contains the text, ignoring case.
The list updates as you change the filter.

Tab, Shift-Tab, the arrow keys, and `j`/`k` move between the items (`j` and `k` are typed in the text box).
Space or Enter toggles a checkbox. Enter on `Clear filters` checks every box, clears the text, and shows every PR.
Esc, or Enter in the text box, closes the dialog.

While a filter is active, which means that a box is unchecked or the text is not empty, the bottom of the list
shows the filter, and the following rules apply:

- `j`/`k`/`g`/`G` only move between the PRs that are shown.
- `O`, `F`, `:openall`, and `:pushall` only act on the PRs that are shown.
- `:N` refuses a PR that the filter hides.
- The selected PR stays in the list after it stops matching the filter, for example when you edit its title,
  until you select another PR or change the filter.
- When no PR matches the filter, no PR is selected, and the keys that act on one PR are disabled.

The filter is not saved, and saving, reloading, and status refreshes still cover every PR.

## FINDING TEXT IN THE DIFF

Press `/` in the diff, or type `:find <text>` in any pane. The diff jumps to the first match as you type. Enter keeps
the search, and Esc cancels it and scrolls the diff back.

The search covers the commit list, the file headers, and the patch, including the `+` or `-` at the start of a line.
For example, `+foo` finds the added lines that start with `foo`. Text in lowercase ignores case, and text with an
uppercase letter matches case.

Every match is highlighted, and the bottom of the diff shows the number of the current match. `n` and `N` wrap around
at the ends of the diff. When a match is past the right edge, the diff shifts sideways to show it.

The search stays active when you select another PR. Press Esc in the diff to clear it.

## FORCE PUSHING

`f` and `F` update the remote branch of a PR after you rebase or amend the local branch, whether or not the PR is
open. They only push branches that already exist on the push remote and that the local branch is ahead of or
differs from. A branch that has not been pushed yet is pushed when you open its PR.

gh-pr-maker asks before pushing, and runs
`git push -u --force-with-lease=refs/heads/<remote branch>:<commit> <push_remote> <branch>:<remote branch>`, where
`<commit>` is the remote commit shown in the confirmation. If someone else pushed to the remote branch since the
last refresh, the push fails and the remote branch does not change. Press `r` to refresh and try again.

## TESTS

```
cargo test
```

The tests use temporary git repositories and a fake `gh` script. They do not contact GitHub.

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
state, failing (`✗`) and pending (`●`) checks, and the review decision. gh-pr-maker refreshes the status every
60 seconds.

## KEYS

Press `?` in the program for the full list.

*List*.

| Key | Action |
|---|---|
| `j` / `k`, `g` / `G` | Move the selection. |
| `a` or Space | Approve or unapprove the PR. |
| `o` | Open the selected approved PR. |
| `O` | Open every approved PR that is not open yet. |
| `e`, `i` or Enter | Edit the body. `t` edits the title. |
| `l` | Focus the diff. |
| `D` | Hide or show the diff panel. The editor fills the right side while the diff panel is hidden. |
| `J` / `K`, `Ctrl-d` / `Ctrl-u`, `]f` / `[f` | Scroll the diff, or jump between files. |
| `r` / `R` | Reload the diff and status of one PR / all PRs. |
| `b` | Open the PR in the browser. |
| `w` or `Ctrl-s` | Save the JSON file. |
| `L` | Show the log of git and gh commands. |
| `q` | Quit. gh-pr-maker asks before discarding unsaved changes. |

*Editor*. The title and body editors use the vim keys of [edtui](https://github.com/preiter93/edtui): normal,
insert, visual, and search modes, motions, `d`/`c`/`y` operators, text objects, undo/redo, and `.` repeat.
In normal mode:

| Key | Action |
|---|---|
| `Esc` or `:q` | Return to the list. |
| `Ctrl-w` `h` / `j` / `k` | Move to the list, the body, or the title or diff. |
| Tab / Shift-Tab | Cycle the panes. |

*Commands*. Type `:` in any pane.

| Command | Action |
|---|---|
| `:w` | Save the file. |
| `:q`, `:wq`, `:x` | Leave the editor, or quit from the list. |
| `:q!` | Quit without saving. |
| `:e!` | Discard the unsaved title and body edits of the selected PR. |
| `:approve`, `:open`, `:openall` | Same as `a`, `o`, and `O`. |
| `:diff` | Hide or show the diff panel. |
| `:N` | Go to PR number `N`. |
| `:log`, `:help` | Show the log or the help. |

## TESTS

```
cargo test
```

The tests use temporary git repositories and a fake `gh` script. They do not contact GitHub.

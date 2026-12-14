# PR FILE SCHEMA

gh-pr-maker reads a JSON file that lists the PRs to open. Each record names a local repository, a local branch,
and the proposed PR title and body. gh-pr-maker writes your edits, approvals, and the opened PRs back into the
same file, so you can quit and resume at any time.

Here is an example file:

```json
{
  "version": 1,
  "prs": [
    {
      "id": "angr-fix-loop",
      "dir": "/workspace/angr",
      "branch": "fix/loop-condition",
      "title": "Phoenix: Do not create short-circuit conditions with multi-statement operands.",
      "body": "The acyclic short-circuit matcher used to ...\n",
      "repo": "angr/angr",
      "base": "master",
      "push_remote": "origin",
      "labels": ["decompiler"],
      "reviewers": ["octocat"]
    },
    {
      "dir": "../cle",
      "branch": "feat/relocation-slots",
      "title": "Add __slots__ to Relocation classes.",
      "body": "",
      "push_remote": "fork",
      "draft": true
    }
  ]
}
```

## TOP-LEVEL FIELDS

| Field | Type | Description |
|---|---|---|
| `version` | integer | Required. Must be `1`. |
| `prs` | array of records | Required. The PRs to open, in the order that the list shows them. |

gh-pr-maker keeps any other top-level field and writes it back unchanged.

## RECORD FIELDS

*Required fields*.

| Field | Type | Description |
|---|---|---|
| `dir` | string | The local git repository. A relative path is relative to the directory of the JSON file. |
| `branch` | string | The local branch to open the PR from. |
| `title` | string | The proposed PR title. It must be a single line. |
| `body` | string | The proposed PR body in Markdown. May be empty or omitted. |

*Optional fields*.

| Field | Type | Default | Description |
|---|---|---|---|
| `id` | string | `<dir>#<branch>` | A unique name of the record. Set it when two records share a directory and a branch. |
| `repo` | string | see below | The target repository, `OWNER/NAME`. |
| `base` | string | see below | The base branch on the target repository. |
| `push_remote` | string | `origin` | The git remote to push `branch` to. |
| `head` | string | see below | The head of the PR as `gh pr create --head` takes it: `BRANCH` or `OWNER:BRANCH`. |
| `draft` | boolean | `false` | Open the PR as a draft. |
| `labels` | array of strings | `[]` | Labels to add. |
| `reviewers` | array of strings | `[]` | Users or `ORG/TEAM`s to request reviews from. |
| `assignees` | array of strings | `[]` | Users to assign. |

gh-pr-maker keeps any other record field and writes it back unchanged.

*Fields written by gh-pr-maker*.

| Field | Type | Description |
|---|---|---|
| `approved` | boolean | You approved this PR for opening. Omitted when `false`. |
| `pr` | object | The opened PR: `number`, `url`, and `opened_at` (an RFC 3339 timestamp, absent for a linked PR). |

You may set `approved` by hand. Do not remove `pr` unless you want gh-pr-maker to open the PR again.

## DEFAULTS

gh-pr-maker derives the defaults from the remotes of `dir`:

- `repo` is the GitHub repository of the remote named `upstream` if it exists, or the GitHub repository of
  `push_remote` otherwise.
- `base` is the default branch of the remote that points to `repo`, as `git remote set-head` records it. If no
  remote points to `repo`, or the remote does not record a default branch, gh-pr-maker asks GitHub through
  `gh repo view`.
- `head` is `BRANCH` when `push_remote` belongs to the owner of `repo`, and `OWNER:BRANCH` when `push_remote` is
  a fork owned by `OWNER`. When `head` is `OWNER:OTHER`, gh-pr-maker pushes `branch` to `OTHER` on the remote.

The diff is computed against `<remote>/<base>` when a remote points to `repo`, or against the local branch
`base` otherwise. Run `git fetch` first if the base branch moved.

Run `gh-pr-maker validate FILE` to print the resolved values of every record.

## OPENING A PR

When you open an approved PR, gh-pr-maker does the following:

1. Saves the file.
2. Checks that `branch` has commits on top of `base`.
3. Looks for an open PR with the same head. If there is one, gh-pr-maker links it in `pr` and does not create a
   new PR.
4. Checks that the remote branch, if it exists, does not differ from `branch`. If it does, opening fails, and you
   need to force push the branch first with `f` (see the README).
5. Runs `git push -u <push_remote> <branch>:<remote branch>`.
6. Runs `gh pr create` with the title, body, and the optional fields, and records the new PR in `pr`.

A record with `pr` is never opened again.

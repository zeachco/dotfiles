---
name: ai-loop
description: >
  Run ai-loop, the autonomous improvement loop: it runs pi on one repo pass
  after pass, working the GitHub issue queue and committing improvements, then
  opens a draft pull request at the commit cap. Use when the user wants to
  improve a repo autonomously over many commits, asks about ai-loop, or wants
  to start, steer, or check a continuous improvement session.
---

# ai-loop

`ai-loop` runs pi in a loop on one repository and improves it, pass after
pass, in a curses TUI. Each pass gets a carte-blanche improvement prompt plus
the open issue queue. At the commit cap it opens a draft PR and stops. The
script is `~/dotfiles/bin/ai-loop`; its `--help` is the full manual.

## When to reach for it

- The user wants to improve a repo autonomously over many commits.
- The user says "run ai-loop", "start the improvement loop", or "keep
  improving this repo".
- The user wants to steer a running loop, switch its model, or see what it did.

## Launch

```sh
ai-loop [--model <ref>] [repo_dir] [directive]
```

Arguments are told apart by shape: an existing directory is the repo, any
other text is the directive. The directive is a short instruction placed ahead
of the base prompt on every pass, to steer the outcome. `repo_dir` defaults to
the current one. `--model <ref>` (or `AI_LOOP_MODEL`) pins the model for every
pass. Inside pi or opencode, `/ai-loop` runs this same loop in the harness
(pi loop extension, opencode loop plugin: same engine, prompts and log file)
and takes the same arguments.

## Steer a running loop

In the TUI, type a note and press Enter at any time, also while pi runs:

- One queued note goes into the next pass as `<USER>...note...</USER>`.
- Two or more queued notes become plan files in `specs/todo/`, committed as
  one spec commit. The loop also documents that folder in the repo's
  AGENTS.md so the agent treats them as approved work.
- `@<hash>` in a note tags a past commit and resolves to `@<short> (subject)`.
- `/model <ref>` switches the model for the next pass. `/model` alone shows
  the current one. A switch never interrupts the running pass.

## What one pass does

1. Check the tree. Uncommitted changes never stop the loop: it commits the
   leftovers, or discards them when the commit fails. It only stops when the
   tree cannot be cleaned (a rebase or merge in progress).
2. Build the prompt: issue queue, queued notes, directive, base prompt. Every
   `AI_LOOP_REFACTOR_EVERY_COMMITS` commits it runs a refactor pass instead
   (`/skill:zeachco-refactor-simplify`).
3. Run pi (cap `AI_LOOP_TIMEOUT`, default 55 minutes), then pause
   `AI_LOOP_PAUSE` seconds and start over.

The issue queue is the open issues with status Todo on the repository board,
assigned to the user, or carrying the `todo` label. The agent moves an issue it
starts to In progress and one it finishes to Done, so the board follows the
loop. No remote, no `gh`, or no auth means no issue list.

## Finalize at the cap

At `AI_LOOP_MAX_COMMITS` new commits (default 100) it creates a temp branch,
pushes it, opens a draft PR against the starting branch, has pi rewrite the
description as a changelog, runs `/skill:zeachco-code-review` on the PR, and
returns to the starting branch. A remote and `gh` are required for the PR;
without them it skips the PR and exits.

## Knobs

| env | default | meaning |
| --- | --- | --- |
| `AI_LOOP_TIMEOUT` | 3300 | seconds per pi run |
| `AI_LOOP_PAUSE` | 3 | seconds between runs |
| `AI_LOOP_REFACTOR_EVERY_COMMITS` | 20 | refactor pass every N commits |
| `AI_LOOP_MAX_COMMITS` | 100 | stop after N new commits |
| `AI_LOOP_MODEL` | none | model reference for every pass |
| `AI_LOOP_PLAIN` | 0 | 1 = no TUI, log to stdout only |

## Logs and stopping

Every log line is appended to
`${XDG_STATE_HOME:-~/.local/state}/ai-loop/<repo-path-with-underscores>.log`.
Without a TTY (piped output, cron) the loop falls back to plain logging on
stdout and that file; notes and the TUI are off. Stop with Ctrl+C or SIGTERM.
The pi run gets its own process group, so the whole group is killed.

## Related

`qa-loop` is the QA sibling: same loop mechanics and TUI, a QA persona, an app
URL, and a hard GitHub gate. See the `qa-loop` skill.

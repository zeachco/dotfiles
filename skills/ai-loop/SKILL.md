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
pass. Each pass gets a carte-blanche improvement prompt plus the open issue
queue. At the commit cap it opens a draft PR and stops. Run it with `/ai-loop`
in a pi session (the loop extension) or an opencode session (the loop plugin).

## When to reach for it

- The user wants to improve a repo autonomously over many commits.
- The user says "run ai-loop", "start the improvement loop", or "keep
  improving this repo".
- The user wants to steer a running loop, switch its model, or see what it did.

## Launch

Open a pi or opencode session on the repo you want to improve, then run:

```
/ai-loop [--model <ref>] [repo_dir] [directive]
```

Arguments are told apart by shape: an existing directory is the repo, any
other text is the directive. The directive is a short instruction placed ahead
of the base prompt on every pass, to steer the outcome. `repo_dir` defaults to
the project directory. `--model <ref>` pins the model for every pass; without
it each pass uses the worker's own default.

## Steer a running loop

These commands work while a loop runs, also mid-pass:

- `/loop-note <text>` queues a note for the next pass. One note goes into the
  next pass as `<USER>...note...</USER>`. Two or more notes become plan files
  in `specs/todo/`, committed as one spec commit; the loop documents that
  folder in the repo's AGENTS.md so the agent treats them as approved work.
  `@<hash>` in a note tags a past commit and resolves to `@<short> (subject)`.
- `/loop-status` shows the run, the commits, the queued notes, and the log
  path. The agent reads the same state with the `loop_status` tool.
- `/loop-pause`, `/loop-resume`, and `/loop-stop` pause, resume, and stop.
- In pi, `/model <ref>` switches the model for the next pass and never
  interrupts the running one.

## What one pass does

1. Check the tree. Uncommitted changes never stop the loop: it commits the
   leftovers, or discards them when the commit fails. It only stops when the
   tree cannot be cleaned (a rebase or merge in progress).
2. Build the prompt: issue queue, queued notes, directive, base prompt. Every
   `AI_LOOP_REFACTOR_EVERY_COMMITS` commits it runs a refactor pass instead
   (`/skill:zeachco-refactor-simplify`).
3. Run the worker (cap `AI_LOOP_TIMEOUT`, default 55 minutes), then pause
   `AI_LOOP_PAUSE` seconds and start over.

The issue queue is the open issues with status Todo on the repository board,
assigned to the user, or carrying the `todo` label. The agent moves an issue it
starts to In progress and one it finishes to Done, so the board follows the
loop. No remote, no `gh`, or no auth means no issue list.

## Finalize at the cap

At `AI_LOOP_MAX_COMMITS` new commits (default 100) it creates a temp branch,
pushes it, opens a draft PR against the starting branch, has the worker rewrite
the description as a changelog, runs `/skill:zeachco-code-review` on the PR,
and returns to the starting branch. A remote and `gh` are required for the PR;
without them it skips the PR and exits.

## Knobs

| env | default | meaning |
| --- | --- | --- |
| `AI_LOOP_TIMEOUT` | 3300 | seconds per pass |
| `AI_LOOP_PAUSE` | 3 | seconds between passes |
| `AI_LOOP_REFACTOR_EVERY_COMMITS` | 20 | refactor pass every N commits |
| `AI_LOOP_MAX_COMMITS` | 100 | stop after N new commits |
| `LOOP_WORKER` | pi | the child that runs each pass (`pi` or `opencode`) |

## Logs and stopping

Every log line is appended to
`${XDG_STATE_HOME:-~/.local/state}/ai-loop/<repo-path-with-underscores>.log`.
Stop with `/loop-stop`; the running pass gets its own process group, so the
whole group is killed.

## Related

`qa-loop` is the QA sibling: same loop mechanics, a QA persona, an app URL,
and a hard GitHub gate. See the `qa-loop` skill.
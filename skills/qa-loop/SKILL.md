---
name: qa-loop
description: >
  Run qa-loop, the QA sibling of ai-loop: a zero-knowledge first-time user runs
  the app, explores every flow, files every concern as a GitHub issue with the
  qa label, and fixes one open issue per pass. Use when the user wants to
  continuously QA an app or website, asks about qa-loop, or wants QA findings
  explored and tracked as issues.
---

# qa-loop

`qa-loop` runs a QA agent in a loop on one project, in the same TUI as ai-loop.
It imports `~/dotfiles/bin/ai-loop`, so the loop mechanics, the note steering,
the tree check, the timeout and the finalize PR are the same code. On top of
that it runs a QA persona. The script is `~/dotfiles/bin/qa-loop`; its `--help`
is the full manual.

## When to reach for it

- The user wants to continuously QA an app or website.
- The user says "run qa-loop", "QA this app", or "explore this app as a new
  user".
- The user wants unclear behaviour found and tracked as GitHub issues.

## Gate: GitHub is required

qa-loop files concerns as issues, so it refuses to start without `gh`, a git
remote, and gh auth. A project without GitHub is not a qa-loop project.

## Launch

```sh
qa-loop [--model <ref>] [repo_dir] [url] [directive]
```

Arguments are told apart by shape: a directory is the repo, an http(s) URL is
the app under test, any other text is the directive (several texts are joined).
The URL is optional. With a URL, every pass is told to open it. Without one,
the first pass finds out how to run the app (README, package.json, Makefile,
docker-compose), starts it, and records what it learned in the project skill
`.agents/skills/run-app/SKILL.md`. Pi discovers that skill on every later pass,
so later iterations start faster. The loop commits that skill file for you.
Inside pi or opencode, `/qa-loop` runs this same loop in the harness
(pi loop extension, opencode loop plugin: same engine, prompts and log file)
and takes the same arguments.

## What one pass does

1. Fix one open issue, if one fits. Same queue as ai-loop: status Todo on the
   board, assigned to the user, or the `todo` label, refreshed before every
   run. Move an issue it starts to In progress and one it finishes to Done. If
   no open issue fits, go to step 2.
2. Run the app. Follow `.agents/skills/run-app/SKILL.md` when it exists, or
   discover the start command and write it there.
3. Explore as a new user. Open the app with the browse MCP tools and walk
   every flow a first-time user would take. Judge what is on the screen, not
   the markup. On a web UI, do not stop at one window size: resize the viewport
   into several shapes (phone, phone landscape, tablet, laptop, wide desktop)
   with the browse MCP `setviewport` tool, and follow a responsive web design
   skill when one is available. Note overflowing text, clipped content, broken
   layout, unreachable controls.
4. File every concern as an issue with `gh issue create`, label `qa` (created
   once when missing). One concern per issue. Check the open issues first and
   never file a duplicate. Do not fix a filed concern in the same pass.

Change code only to fix a listed open issue. Steps 2 to 4 do not touch code.

## Differences from ai-loop

- No periodic refactor pass, and no code-review skill at the commit cap (those
  are dotfiles skills that do not exist in arbitrary projects).
- It commits whatever the agent leaves under `.agents/` before each tree check,
  so the run-app skill survives.
- `QA_LOOP_*` knobs map onto the `AI_LOOP_*` ones and win when both are set.
  `AI_LOOP_REFACTOR_EVERY_COMMITS` has no effect here.

| env | default | meaning |
| --- | --- | --- |
| `QA_LOOP_TIMEOUT` / `AI_LOOP_TIMEOUT` | 3300 | seconds per session |
| `QA_LOOP_PAUSE` / `AI_LOOP_PAUSE` | 3 | seconds between runs |
| `QA_LOOP_MAX_COMMITS` / `AI_LOOP_MAX_COMMITS` | 100 | stop after N commits |
| `QA_LOOP_MODEL` / `AI_LOOP_MODEL` | none | model reference for every pass |
| `QA_LOOP_PLAIN` / `AI_LOOP_PLAIN` | 0 | 1 = no TUI, log to stdout only |

## Logs and stopping

Every log line is appended to
`${XDG_STATE_HOME:-~/.local/state}/qa-loop/<repo-path-with-underscores>.log`.
Same TUI, note steering, and stop (Ctrl+C / SIGTERM) as ai-loop.

## Related

`ai-loop` is the improvement sibling: same loop mechanics and TUI, a
carte-blanche improvement persona, and no GitHub gate. See the `ai-loop` skill.

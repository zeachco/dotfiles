---
name: say
description: >
  Use the `say` tool to speak a short summary out loud at the end of a
  task, a specific subtask, or when the result needs human attention.
  Keep it brief: one or two plain sentences, no markdown, no code
  identifiers, no file paths. Reference what you were working on in a
  very short, almost abstract way.
---

# `say` usage guide

## When to call `say`

Call `say` after finishing a unit of work — a fix, a feature, a test run,
or any meaningful step the human should hear about without reading the
log.

Good triggers:

- **End of a task**: a bug fix, a new feature, a refactor, a config change
- **End of a subtask**: one step in a multi-step workflow is done
- **Needs attention**: the result is ready for review, a test failed, a
  decision is needed, or something went wrong

## How to write the message

Write for listening, not reading:

- One or two sentences, max 600 characters
- Plain words — no markdown, no backticks, no code identifiers
- No file paths — say "the fetch script", not `/home/.../fetch.sh`
- No line breaks — one spoken paragraph

## Reference your work very briefly

The message must include a very short, almost abstract reference to what
you were working on. The human does not need the full context again, just
enough to know which piece of work the sound belongs to.

Good examples:

> "Fixed the broken theme reload, and all 12 tests pass."

> "Deployed the new dashboard — it is live at the staging URL."

> "The database migration ran. 3 tables renamed, no errors."

> "Updated the los reporter lifecycle. Sidebar agent stays visible after
menu close."

## Bad examples

> "I have completed the implementation of the fix for issue #42 which
was about the theme reload. The fix involved changing the reload
function in the theme manager module. All 12 unit tests pass."

Too long, too detailed. The first example above says the same thing in
one sentence.

## What NOT to do

- Do NOT call `say` for every trivial tool call — only after meaningful
  units of work
- Do NOT read code or config values aloud — summarize what happened
- Do NOT ask the human to do something unless it is needed — if the
  result is ready and no action is required, just state it

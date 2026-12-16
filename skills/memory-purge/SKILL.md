---
name: memory-purge
description: >
  Purge local agent memory to keep the harness context small. Use when asked to
  clean up, purge, prune, or compact memories, when the memory index grew too
  large, or when a harness feels bloated. Covers the pi memory directory and
  the shared memory layout other tools (opencode) use. Reports first, then
  removes stale and orphan entries with a git snapshot.
---

# Memory purge

Agent memory bloats the harness. `MEMORY.md` is injected into every pi
session, and old topic files get re-read for nothing. This skill shrinks the
memory directories back to a useful size.

## Where memory lives

| Harness            | Directory                |
| ------------------ | ------------------------ |
| pi                 | `~/.pi/agent/memory/`    |
| opencode / shared  | `~/.agents/memory/`      |

Both directories exist only when the tool keeps a memory store there. The
script takes directories as arguments and skips missing ones; the defaults are
the two paths above. Pass extra directories when a tool stores memory
elsewhere.

## Workflow

1. **Report** (read-only, always first):

   ```bash
   scripts/purge-memory.sh report [--days N]
   ```

2. **Judgment pass.** The report lists every stale, orphan, and broken entry
   by name. Apply the criteria below and drop the ones that must stay from
   the purge plan. Never act on the age rule alone when a topic is clearly
   still useful.

3. **Purge:**

   ```bash
   scripts/purge-memory.sh purge [--days N] [--push]
   ```

4. **Tell the user** what went out: counts per category, bytes freed, and the
   commit hash when a snapshot was made.

## What the script does

- **stale** — unpinned topic files with mtime older than `--days` (default 90)
- **orphan** — topic files with no `MEMORY.md` index line (never injected,
  pure disk weight)
- **broken** — index lines whose file is missing on disk

`purge` deletes all three, rewrites `MEMORY.md` without their lines, and
commits the result when the directory is a git repo. The pi memory dir is
usually a private git repo, so deleted content stays recoverable from
history. `--push` pushes the snapshot to the remote.

Entries marked `[pin]` in the index are never touched, in any mode.
`HANDOFF.md`, `README.md`, and `memory.jsonc` are never touched.

## Judgment criteria

Keep:

- Development work: code, repos, debugging, fixes
- Product decisions or requirements
- Infrastructure or server configuration
- Hardware specs and machine-local state: paths, env files, ports, other
  boxes on the LAN
- Explicit user preferences and cross-project facts

Remove:

- Personal trivia without dev or product relevance
- Outdated notes and temporary state that no longer applies
- Duplicates, and facts the project already records in its own git-tracked
  `AGENTS.md`, `docs/`, or skills — the repo is the source of truth, a second
  copy only goes stale

When unsure, keep the memory and say so in the summary.

## Safety rules

- Purge while no agent session is actively writing memory. A live session can
  add a topic file or an index line between the report and the purge, and the
  rewrite can race those writes. The script warns when `MEMORY.md` changed in
  the last minute.
- Run `report` before `purge` and show the user the counts.
- If the purge would remove more than a quarter of the topics, confirm with
  the user first.
- Never delete a whole memory directory, and never `rm -rf` anything outside
  the classified files.
- For a judgment-only pass inside pi (index entries only, topic files kept),
  use the `remove_memory` tool or the `/memory-purge` prompt template. This
  skill is the mechanical path: it also deletes the topic files.
---
description: Clean up memories that don't serve development or product context, including facts a project already records in its own git-tracked agent or skill files. When unsure about relevance, ask with a short summary.
---

Review the memories in ~/.pi/agent/memory/ and identify which to remove.

**Keep criteria:**
- Development work (code, repos, debugging, fixes)
- Product decisions or requirements
- Infrastructure or server configs
- Hardware specs or setup details

**Remove if:**
- Personal trivia or preferences without dev/product relevance
- Outdated notes or temporary state
- Duplicates of information elsewhere
- Irrelevant to current or future work
- A project already records it in its own git-tracked files (see below)

Skip any entry marked `[pin]` in the index. `remove_memory` refuses pinned entries.

## Facts the project already owns

A project's own files are the source of truth for that project: `AGENTS.md`, `CLAUDE.md`,
`docs/`, and project-scoped skills (`.pi/skills/`, `.claude/skills/`, `skills/`). They are
git-tracked, they travel with the repo, and every agent session in that repo loads them. A
memory that repeats one of them is a second copy that only goes stale.

Remove memories that repeat:
- Conventions, build and test commands, verify loops, commit style
- Architecture notes and design rules the project already documents
- Skill instructions — the skill file is the source of truth, not a memory about the skill
- Anything you would rather add to the project's `AGENTS.md`

Keep what the repo cannot hold:
- Machine-local state: paths, env files, keyrings, ports, other boxes on the LAN
- Facts about code the user does not control: third-party tools, upstream bugs, registry limits
- Cross-project facts and explicit user preferences

## How to check a project memory

Check only memories that name one project you can find on disk. The path is usually in the
memory body (for example `/home/olivier/dev/aeon`). Skip the check when the memory is not about
one repo, or the repo no longer exists.

Delegate the check to a subagent. Do not read the repo yourself: a full `AGENTS.md` and skill
tree floods this context. The subagent starts fresh, so spell out the brief:

> Read `<repo>/AGENTS.md`, `<repo>/CLAUDE.md`, `<repo>/docs/`, and the skill dirs in `<repo>`.
> Does any of them already state this: "<one sentence claim from the memory>"? Answer yes or no,
> and quote the file and line that covers it. Change nothing.

Then decide:
- Covered → remove the memory.
- Partly covered → rewrite the memory so it keeps only what the repo does not state.
- Not covered, or the repo has no agent files → keep the memory.

Check `~/dotfiles` the same way before keeping a memory about a config, a harness setting, or a
skill. Those facts belong in that repo's `AGENTS.md` or in the skill itself, and are usually
already there.

**For uncertain cases:**
Before removing a memory, report:
- Its title
- A 2-3 sentence summary
- Your recommendation (keep/remove)

Use `remove_memory` to delete items you choose. Report your final cleanup summary.

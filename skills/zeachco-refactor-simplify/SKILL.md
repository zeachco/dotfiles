---
name: zeachco-refactor-simplify
description: >
  Refactor and simplify code in a repo, a branch, or the current working tree, built for
  large repositories: explore with sub-agents that verify facts, plan in the orchestrator,
  then apply deep changes with sub-agents while the orchestrator keeps the bird's-eye view.
  Delete dead code, unify repeated concepts (DRY), inline unnecessary abstraction, name
  magic numbers, repair over-reaching module boundaries, restore predictable file order,
  and split oversized units — always behaviour-preserving. Use when asked to refactor,
  simplify, clean up, de-duplicate, DRY, remove dead code, split a big function or file,
  tame a messy module, or run a refactor pass that must not change behaviour. Runs are
  budgeted: a run does a few changes well, defers the rest with evidence, and the next run
  chains from that backlog. Targets Rust, JavaScript, TypeScript, and Python first.
---

# Refactor & simplify

Make the code say what it does in fewer, plainer pieces, and keep only the complexity that
buys something. This runbook is built for **large repositories** and **small-context
orchestrators**: the session holds the map, the notes, and the plan — never the codebase.
A run is a budgeted slice of the work: it does a few changes well, defers the rest, and the
next run continues from there.

## Roles

| role | who | holds |
| --- | --- | --- |
| **Orchestrator** | this session | scope, the concept map, the notes, the plan, gate results, commits |
| **Scout** | exploration sub-agent | one question over one area; returns conclusions with `path:line` evidence |
| **Apply** | worker / completion sub-agent | one plan row; returns *done* or *blocked*, nothing else |

Four rules shape everything:

1. **The orchestrator never reads whole files.** It holds the bird's-eye view — the concept
   map of the repo — plus one plan row and one file region at a time. When a step would need
   more than that, that is the signal to delegate or to write a note, not to read more.
2. **Sub-agents are fresh processes.** They have not seen this conversation. Every brief is
   self-contained: absolute repo path, the files or area, the question, the output format,
   and the cap.
3. **Sub-agents return conclusions, not code.** Every claim carries `path:line` evidence.
   Nothing wider than ~25 lines comes back per call. Paste-ready code belongs to the apply
   phase, and only inside a diff.
4. **Apply sub-agents speak only when it matters.** A finished row is reported in a few
   words; a row that turns out impossible is reported with the reason and what was tried.
   The orchestrator reviews every diff itself — a report is never proof.

Any harness's agent tool will do (pi `subagent` with `scout` / `worker` / `completion`;
Claude Code `Agent`; Codex task tool; opencode agent).

## Runs: quality over quantity

A run is a budgeted slice of the work, not the whole job.

- **Findings are cheap; doing them well is not.** The run's measure is rows finished well —
  anchor verified, gate green, diff read, committed per theme — not findings collected. A
  run that found forty things and fixed five of them well is a good run.
- **Budget the plan, not the findings.** Phase 1 may collect dozens of findings. Phase 2
  selects the highest-value rows that fit the run's budget and defers the rest with their
  evidence. The budget depends on the harness: a small context window, few sub-agent slots,
  or a weak apply model all mean fewer rows. When in doubt, plan fewer.
- **Runs chain.** A run that did A..D leaves the rest in the backlog. The next run starts
  from the backlog: re-verifies each deferred row against the current code, promotes what
  is still valid, and continues the sequence — expecting D..G, not A..Z. It does not
  re-litigate A..D: the rejection memory says why.

## The phases

| phase | you produce | you hold in context |
| --- | --- | --- |
| 0. **Scope** | `00-baseline.md` | the scope, one gate command |
| 1. **Explore** — scouts verify facts | `01-inventory.md`, `02-findings.md` | one scout report at a time |
| 2. **Plan** — the orchestrator decides | `03-reference.md`, `04-plan.md`, `05-do-not-touch.md` | the notes you are writing |
| 3. **Apply** — sub-agents do the work | diffs, commits, `06-progress.md` | one plan row + the diff it produced |
| 4. **Close out** | `why:` comments, rejection note, backlog handover | `05-do-not-touch.md` + one code site |

Never mix phases. Finish and write the notes of a phase before starting the next; if you
are interrupted, the next session resumes from the notes alone. The notes are the state.

## Phase 0 — Scope and baseline

Notes live in the target repo, never in the repo history:

```bash
root=$(git rev-parse --show-toplevel); notes="$root/.complexity-pass"
mkdir -p "$notes"; grep -qxF '.complexity-pass/' "$root/.git/info/exclude" 2>/dev/null \
  || echo '.complexity-pass/' >> "$root/.git/info/exclude"
```

Then check for a backlog from a previous run — kept notes, an agent-memory entry, or a
`docs/` note. If one exists, its deferred rows are this run's starting point: this run
continues the previous one, it does not restart it (see *Runs: quality over quantity*).

Then fix the **scope** — what "the current work" means for this pass:

```bash
git status --short          # the current work, including the user's WIP
git diff --stat             # unstaged size
git diff --cached --stat    # staged size
```

- Default scope: the files touched by the working tree and the current branch, plus the
  files those touch that are demonstrably part of the same concept. Widen to the whole repo
  only when the user asks, or when a repetition found inside the scope is clearly the same
  code in files outside it.
- If there is no current work, scope = the last commit range (`git diff --stat <base>..HEAD`)
  or the directory the user named.
- **In a large repo, scope is also a chunking plan.** If the scope is a whole repo or a big
  subtree, split it by top-level area (package, crate, service, domain module) now. Phase 1
  explores one area per scout; phase 3 applies rows area by area. The orchestrator never
  holds more than one area's detail at a time.
- **Do not touch the user's uncommitted work beyond what the pass requires**, and never
  attribute it to yourself. Half-finished WIP is a `?` row in the plan, not a silent fix.

Write the gate you will use after every change — one command, discovered now, not later,
with its pre-existing failures recorded. Pick the cheapest real check the repo has, plus the
typecheck/build if separate:

```markdown
# 00-baseline.md
scope: <files, range, or areas>
gate: <exact command>   # cargo test · bun test / npm test + tsc --noEmit · pytest (+ ruff)
baseline: <N pass / M fail — name the failures>
build: <exact command>  # the cheapest real typecheck/build, if different from the gate
```

A red baseline is normal. Without it you cannot tell your damage from the existing damage.

## Phase 1 — Explore

Scouts gather the facts; the orchestrator writes the notes. Rules for the whole phase:

- **With a backlog from a previous run, verify it first.** Brief a scout to confirm each
  deferred row: does the target still exist, is it still worth doing, has the code around
  it changed? Promote the still-valid rows; drop the ones the code already resolved.
- **Hand everything wider than ~60 lines to a scout.** List with `rg`/`git` yourself; brief
  a scout for anything that needs reading.
- **One scout, one question, one area.** In a large repo, fan scouts out per area (one at a
  time, or in parallel when the slot budget allows — check `slot_status` / the harness
  equivalent before starting local children). A scout that covers three areas returns three
  shallow answers.
- Write each report into its notes file **the moment it comes back**, in your own short
  words, then drop the rest. If you cannot summarise it in five bullets, the brief was too
  broad — re-cut it.
- Anything you cannot classify goes in `02-findings.md` under `?` with the reason. Later
  sessions decide; nothing is deleted on a guess.

The orchestrator's bird's-eye deliverable is the **concept map** in `01-inventory.md`: area →
concept owned → boundary verdict. Everything in phase 2 is planned against that map, not
against files.

The collections, in this order:

**A. Inventory + concept map** → `01-inventory.md`

```bash
git ls-files -z -- '*.rs' '*.ts' '*.tsx' '*.js' '*.py' \
  | xargs -0 wc -l | sort -rn | head -40      # biggest files
git log --since=6.months --name-only --pretty=format: | sort | uniq -c | sort -rn | head -30
rg -n 'TODO|FIXME|HACK|XXX|@deprecated' | head -40
```

Brief the scout to answer, for the area's files in scope only: what concept each file owns,
which files duplicate the same concept, and where a file is doing three unrelated things.
Record: area, file, lines, concept, one line of verdict. This file stays under ~120 lines
for the whole repo — it is the map, not the territory.

**B. Dead code** → `02-findings.md` § dead

Ask the scout to prove absence, not to guess: unused exports and files (no importer
anywhere, including tests, scripts, configs and dynamic `import()`), unreachable branches
(guarded by a constant or a flag that is never set), parameters never passed, fields never
written or never read, commented-out code, feature flags past their date, compatibility
shims for versions no longer supported.

```
Report only candidates you can prove are unreferenced, with the search you ran:
- path:line — symbol — proof it is dead (rg pattern + zero hits, or the constant that
  makes the branch impossible) — related remains (a similar live symbol?)
Cap: 25 rows. Say "unproven" explicitly for anything you suspect but could not prove.
```

Exclude from "dead": public API surface of a published package, entry points referenced
only from config, DI/plugin hooks invoked by name, `#[cfg]`-gated platform code, and tests.
Ambiguous ones go to `?`.

**C. Repeated concepts (DRY)** → `02-findings.md` § repeated

Gather **concepts**, not code: retry/backoff loops, error mapping, validation, fetch
wrappers, date/number formatting, path/URL building, config reads, DB session setup,
design tokens, test fixtures/harness setup. For each, the scout returns the concept in one
sentence, every `path:line` site, and how much the sites differ.

```
Cluster the matches into concepts. For each concept: a one-sentence definition,
all call sites as path:line, and the differences between them (arguments, defaults,
error behaviour, types). Skip anything with fewer than 3 sites.
Cap: 8 concepts, 20 site lines each.
```

**D. Suspicious complexity** → `02-findings.md` § complex

Only where the scout can quote the reason: nested conditionals three levels deep,
boolean-parameter soup, one-method classes, single-use indirection, duplicated validation,
defensive branches for impossible states, comments narrating the next line, one-liners that
need a paragraph to read. For each, the scout must also say whether the complexity looks
**load-bearing** — a tight loop, inlined hot path, manual index math, a cache, a
precomputed table, a workaround with a link — because that decides between deleting and
keeping.

**E. Oversized units** → `02-findings.md` § oversized

Size is measured per unit, and the tolerance differs by unit:

| unit | tolerance | signal to report |
| --- | --- | --- |
| function / method | **strict** | > ~40 lines, > 3 nesting levels, > 4 parameters, or more than one reason to change |
| file / module | **moderate** | > ~400 lines, or owning more than one concept (per 1A) |
| class / struct impl | **lenient** | acceptable when large but cohesive; report only when the same big shape repeats across many types |

```
For each unit over its tolerance: path:line-range, unit kind, size, the distinct
responsibilities you can name (one line each), and which of them could stand alone
under a name. For Rust files with inline tests (#[cfg(test)] mod tests), report the
production and test line counts separately.
Cap: 20 rows.
```

**F. Magic numbers and untyped boundaries** → `02-findings.md` § magic, § untyped

Magic numbers: bare numeric literals with meaning (durations, sizes, limits, ratios) that
are not already named.

```
Report bare numeric literals that carry meaning, as path:line — literal — meaning —
certainty (certain: <where documented> | guess). Skip 0, 1, -1, array indices, and
test fixtures. Cap: 20 rows.
```

Untyped boundaries (TypeScript/Python): functions that return `any` (or the language's
escape hatch) at an I/O or external-API edge — storage reads, `fetch`/HTTP wrappers, JSON
parsing, env/config reads, message handlers — where every caller then re-asserts the type
by hand. Report `path:line`, the function, and how many callers cast its result. Cap: 10
rows. In Rust this is mostly a non-issue; skip unless the user asks.

**G. Boundaries and over-reach** → `02-findings.md` § boundary

Modules must talk through their public surface. Report:

```
For the area, report over-reach:
- path:line — importer — what it reaches into (another module's internal file, a
  non-public symbol, a deep path like src/a/b/c internals) — the public surface that
  should have been used, or why none exists
Also: shared/util modules that import domain internals; layers that skip levels;
circular imports; one module mutating another domain's state through a helper.
Cap: 15 rows.
```

**H. File shape — order and barrels** → `02-findings.md` § shape

A file should read the same way everywhere. The canonical order:

1. imports
2. type and constant definitions
3. function / class definitions
4. callable / main logic (entry wiring, the invocation)
5. exports

(Rust: `use`/`mod`, then types, consts, functions, impls — tests move out to a colocated
spec file, see phase 2. Python: imports, constants, types, functions, classes, then
`if __name__ == "__main__":`. A file that ends with its main wiring at the top, or defines
helpers after the code that calls them in random order, is a violation.)

Barrels (`index.ts`, `__init__.py`, re-exporting `mod.rs`) are tables of contents: a list
of re-exports and nothing else.

```
For the area's files, report:
- files whose order violates the canonical layout — name the violation, one line each
- barrel files containing business logic, computed values, side effects, or re-exporting
  everything from a whole directory without curation
Cap: 15 rows each.
```

## Phase 2 — Plan

The orchestrator turns the findings into the documents phase 3 obeys. Nothing else
survives: after this phase, the notes are the task.

### The quality compass

Every plan row serves at least one of these. When a row does not, drop it.

| quality | the test |
| --- | --- |
| **Less is more** | After the change there are fewer moving parts, or the same parts do less. A rewrite that only rearranges the same complexity is not a simplification. |
| **DRY** | Rule of three: unify at three real sites. At two, duplication is cheaper than the coupling. |
| **No unnecessary abstraction** | An abstraction earns its place with two or more real callers, or a documented seam (a test double, a plugin boundary). A single-use interface, a one-implementation strategy, a factory with one product, a wrapper around one function: inline it. |
| **No over-reach** | Modules communicate only through public surface. A shared concept lives at the lowest layer all its callers already depend on. |
| **No magic numbers** | A meaningful literal is either named for its meaning or carries digit separators. A literal whose meaning is a guess stays a literal — a wrong name is worse than no name. |
| **Predictable files** | Every file reads imports → definitions → callable/main logic → exports. |
| **Thin barrels** | A barrel lists re-exports and holds no logic. |

### Budget the run

Findings are not a to-do list. The run commits only to what it can do **well**: anchor
verified, gate green, diff read, committed per theme. Better five rows done well than
twenty half-done.

Select the rows in this order:

1. **Score the findings by value.** Dead code and boundary repairs first — they remove
   whole concepts and fix structure; then DRY unifications; then inlining unnecessary
   abstraction; then magic numbers and file shape; then extractions and simplifications.
2. **Take rows from the top until the budget is spent.** A budget is a handful of rows —
   often under ten — across at most two or three themes. The budget is a harness decision,
   not a code decision: size it to the context window, the free sub-agent slots, and the
   apply model. When in doubt, plan fewer.
3. **Defer everything else.** Every finding that does not make the cut becomes a row in the
   `deferred` section of `04-plan.md`, with its evidence pointer and a one-line reason.
   Nothing is thrown away.

A row that cannot be done well — the shape is unclear, the anchor is unstable, the gate is
flaky — is deferred with that reason, not forced.

### `03-reference.md` — the canonical shapes

One section per repeated concept from 1C that you decided to unify:

```markdown
## <concept>
shape:      <module path to create or existing home> — signature, in one line
sites:      <path:line>, <path:line>, ...
variances:  <what differs and how the shape absorbs it, or why it cannot>
not-now:    <sites to leave, and why>
```

Rules that keep a de-duplication safe:

- **Unify the concept, not the coincidence.** Identical-looking code that changes for
  different reasons stays apart; it is cheaper to read twice than to change once and break
  half the app.
- If the sites differ in behaviour, unify the skeleton and keep the difference as an
  explicit argument — never as a flag that re-selects the two old bodies.
- **One home per concept**, named after the concept (`retryWithBackoff`, not `helpers`),
  placed at the layer all its callers already depend on. If the callers disagree on the
  layer, stop: the concept is not shared, only similar.
- Types stay with their concept; no `utils` bucket, no barrel re-export of everything.

The shape is a sketch, not a mandate — a few lines are enough for an apply sub-agent to
implement. Say plainly when you are unsure and leave it open.

### `04-plan.md` — the ordered task list

One row per change. Fixed columns, so an edit tool can tick a row and a small model can
execute it without re-deriving anything:

```markdown
- [ ] T1 | src/api/client.ts:120-178 | extract the retry loop into retryWithBackoff | ~40 lines | check: bun test client | theme: dry
- [ ] T2 | src/api/client.ts, src/jobs/run.ts | use retryWithBackoff at both sites | ~15 lines | check: bun test | theme: dry
- [ ] T3 | src/legacy/old-report.ts | delete file (dead: 02-findings § dead #4) | ~0 lines | check: build | theme: dead
- [ ] T4 | src/domain/a.ts | stop importing src/domain/b internals; use b's public API | ~10 lines | check: cargo test -p b | theme: boundary
```

The plan ends with the rows this run commits to, then a `deferred` section for everything
the budget cut:

```markdown
## deferred — the next run starts here
- D1 | src/x.ts:40-80 | extract the retry loop | evidence: 02-findings § repeated #2 | reason: budget spent on dry theme
- D2 | src/y.py:10-60 | split the parser file | evidence: 02-findings § oversized #3 | reason: needs the extract shape planned first
```

Deferred rows are not executed by this run. The next run re-verifies them with a scout,
promotes the still-valid ones to T rows, and continues the sequence.

Rules:

- **Every row carries a `theme:` tag**, set when the row is written, not reconstructed from
  the diff afterwards. The tag becomes the commit. Themes seen so far: `dead`, `dry`,
  `inline` (removing an unnecessary abstraction), `boundary` (over-reach), `magic`,
  `shape` (file order, barrels), `extract`, `simplify`. A row belongs to one theme; if it
  serves two, split it.
- **Behaviour-preserving only.** A bug fix or behaviour change you spot goes into the plan
  as a separate row marked `behaviour: <what changes>`, for the user to approve — never
  bundled into a simplification.
- **Small rows.** One file, one concept, roughly ≤50 changed lines. A row you cannot state
  in one line is two rows.
- **Order: delete → unify → inline → reorder → extract → simplify.** Deleting first shrinks
  everything after it; unifying before extracting prevents extracting the same code four
  times; file-order rows are cheap and make every later row easier to anchor.
- Delete rows come with their proof transcribed (`02-findings § dead #n`), because the
  proof justifies the deletion in review and in the commit message.
- **Magic numbers, with a grain of salt.** Large literals get digit separators where the
  language has them (`86_400_000`, not `86400000`; Rust, JS/TS, Python all accept `_`) —
  anything with more than four digits, as part of whichever row touches the line, or as one
  sweep row per file. A literal whose meaning is **certain** — documented elsewhere, used
  in the same role at several sites, or obvious from the expression — becomes a
  self-documenting constant named for the meaning (`ONE_DAY_MS = 24 * 60 * 60 * 1000`),
  placed beside its callers. One-use constants that only restate the expression
  (`const THOUSAND = 1000`) are not an improvement.
- **Untyped boundaries, rarely and lightly.** When an I/O or external-API wrapper returns
  `any` and its callers each cast the result, give the wrapper a type parameter the caller
  supplies, defaulting to the safe unknown (`readLocalStorage<T = unknown>(key)`). Only at
  the edge where the code meets the outside world, and only when leaving it as is forces
  boilerplate on every caller. No sweeping `any` hunt.
- **Rows are verified on the spot.** Anchor line numbers shift after earlier same-file
  rows, and scout reports can name symbols that do not exist. Identify each target by
  content, verify it is present before executing, and re-cut the row if the scout
  hallucinated it.
- **The deferred section is the run's honest remainder.** Phase 3 never executes it; phase
  4 hands it to the next run. A deferred row keeps its evidence pointer, so the next run
  does not re-derive it from scratch.

### `05-do-not-touch.md` — the kept complexity

Every piece of complexity you decided to keep because it is an optimisation or a
deliberate workaround goes here with the reason and how to verify it:

```markdown
- src/render/hot-path.ts:88 — manual index loop instead of map, keeps the per-frame
  allocation at zero. Kept inline, comment added: // why: 0 alloc/frame, see bench/draw.ts
  verify: bun bench draw
```

Two ways to keep complexity honest, and the plan says which one per case:

1. **Encapsulate** — move it behind a name that states the intent (`fastPathFor…`,
   `precomputedTable`), so the caller reads simply and the ugliness has one home with a
   documented reason.
2. **Comment** — when inlining is the point, keep the lines and add a `why:` comment above
   them: the constraint, the measurement, and how to check it. A comment that narrates the
   code is deleted; a comment that records a reason is the price of keeping the code
   unreadable.

Complexity with no reason and no measurable benefit is not kept — it is deleted in a row.
If you cannot find the reason and cannot measure it, offer to measure (a bench or a test)
rather than trusting the shape.

### Extraction — when a unit is too large

Each row from 1E becomes an extract row, or a line in `05-do-not-touch.md` saying why the
size is earned. The tolerance ladder decides:

- **Functions first, strictly.** A function doing two nameable things becomes two
  functions; a block that needs a comment to introduce it becomes a function named after
  the comment. Extract a utility only when the piece has a name that stands without its
  caller — otherwise it is a private helper beside the caller, not a shared module.
- **Files moderately.** Split a file when it owns more than one concept, along the concept
  boundary from 1A — never into `part1`/`part2`. When you split, the pieces follow the
  canonical file order from 1H.
- **Classes leniently.** A big class with one cohesive responsibility stays. Extract when
  the same large shape repeats across many types — that is a repeated concept (1C), and the
  extraction is a shared trait, base, or utility, not a per-class split.
- **Inline tests move to a colocated spec file.** In Rust, when the file is over its
  tolerance, move `#[cfg(test)] mod tests` to `<file>_spec.rs` next to it and keep a stub:

  ```rust
  #[cfg(test)]
  #[path = "parser_spec.rs"]
  mod tests;
  ```

  The spec file keeps `use super::*;` so private items stay reachable. Do this before
  splitting production code; it often brings the file back under tolerance by itself.

An extraction is behaviour-preserving by construction only if the extracted piece keeps its
inputs, outputs, and side-effect order. Anything else is a `behaviour:` row.

## Phase 3 — Apply

Work the plan top to bottom, one row at a time. The orchestrator keeps the intent and the
map; the apply sub-agent does the deep work; the diff is the only proof. The loop, per row:

1. **Load only the row and the target.** Read the row from `04-plan.md`, then the cited
   file region (`read` with offset/limit around the lines, not the whole file).
2. **Write the brief and dispatch.** Two tiers:
   - **Mechanical row** (rename, delete a file, reorder a file, replace a call site): a
     cheap typing sub-agent (`completion`/`code` in pi) with the exact file, the exact
     before/after, and the exact check.
   - **Deep row** (extract, unify, boundary repair — anything with judgement): a `worker`
     sub-agent that may read, run tests, run linters, and use codemode to verify. It gets
     the intent and the shape, not a line-by-line script.

   The brief template:

   ```markdown
   # <row id> — <absolute repo path>
   Task: <the plan row, verbatim>
   Intent: <why this change, what gets simpler — one or two sentences>
   Anchor: <path + the content that identifies the target; line numbers may have shifted>
   Shape: <the sketch: target signature/structure, or the exact before/after for a
           mechanical row>
   Check: <the gate command from 00-baseline.md, plus anything row-specific>
   Rules: behaviour-preserving unless the row says `behaviour:`; make the check green
   against the baseline in 00-baseline.md; touch nothing outside the anchor; commit
   nothing; leave no notes or scratch files behind.
   Report: at most a few lines — "done, <check> green" — or "BLOCKED: <what is
   impossible, what you tried, what you need>".
   ```

3. **Wait for the report; expect silence beyond it.** A row that comes back BLOCKED is not
   a failure — it is information. Re-cut the row, do the row yourself, or stop and ask the
   user. Never send the same brief back unchanged and hope.
4. **Verify, always.** Read `git diff` yourself — never trust a sub-agent's success report —
   and run the gate. Failures are compared to the baseline, not to zero. A diff that does
   the opposite of the intent, or touches files outside the anchor, is reverted
   (`git checkout -- <file>`) and re-cut.
5. **Record.** Tick the row (`- [x] T3 | …`), and append one line to `06-progress.md`:
   `T3 done — removed old-report.ts, gate green (baseline + 0) — <commit or WIP>`.
   A row that turns out wrong is marked `- [ ] T3 skipped — <why>` and, if it is real work,
   re-cut as new rows. Do not silently drop it. Tick and append in the same step as the
   commit.
6. **Commit per theme, as you go.** Rows with the same `theme:` tag form one commit; commit
   when the theme's last row is green, not at the end of the pass. See *Commit grouping*.
7. **Context checkpoint.** After the commit, forget everything except `04-plan.md`'s next
   unchecked row, the last line of `06-progress.md`, and the current file. If you notice
   you are re-reading things you already decided, re-read the notes file instead — the
   decision is written down.
8. **Stop when the committed rows are spent.** When every T row is checked or skipped, the
   run is done — even if findings remain. The `deferred` section is the next run's job, not
   unfinished business.

### Commit grouping

The branch is read by a reviewer, so each commit states one intent and nothing else.

- **Order commits so each is small and self-contained**: cross-file sweeps first (a type
  rename, one shared union), then deletions and visibility narrowing, then shared names and
  helpers, then single-file extractions, then tests last.
- **Never bundle a sweep with an extraction.** A rename across 15 files and the split of
  one function must not share a commit, even when they touch the same file.
- **The message says the intent and the behaviour claim**: a one-line title naming the
  theme, bullets for what moved where, and "no behaviour change" or the exact change.
- **Every commit passes the gate and the typecheck**, not just the tip.
- **Note unavoidable coupling in the message.** If a signature change forces a call-site
  edit in another file, put the call-site edit in the same commit and say so; if a helper
  is defined in one commit and used in the next, say that too.
- **Do not run the pre-push hook blind.** Some repos' hooks run tests that call `git init`
  with the hook's `GIT_*` variables inherited, which can flip the shared `core.bare` to
  `true` and break every worktree. If git says "must be run in a work tree" after a push,
  run `git config core.bare false` in the main checkout and report the failing test rather
  than skipping the hook.

Stop and ask the user when: a row would change behaviour, a deletion has an unclear proof,
two concepts want the same name, an apply sub-agent reports a boundary that cannot be
crossed as planned, or the gate breaks in a way the baseline cannot explain. The pass can
always pause: the plan is on disk.

## Phase 4 — Close out after a green run

When every row is checked or skipped and `06-progress.md` has its final gate line, the
notes have done their job. Close out so the next pass starts clean.

1. **Persist the kept complexity in code, not in notes.** Walk `05-do-not-touch.md` entry
   by entry. Each one must already be honest in the code — an encapsulating name, or a
   `why:` comment on the kept lines (the constraint, the measurement, how to check). If an
   entry's reason exists only in the notes, add the comment now. It is the only record that
   survives the deletion.
2. **Keep the rejection memory.** The skipped rows and the "judged not worth it" verdicts
   live only in the notes. Copy them — one line each, with the verdict — into the PR
   description, a short `docs/` note, or agent memory, so a future pass does not re-flag
   and re-litigate them.
3. **Hand over the backlog, then delete the notes.** If the run deferred rows, persist them
   where the next run will find them: agent memory, a `docs/` note, or the notes directory
   kept as is. A run with nothing deferred may `rm -rf "$notes"` outright — the commits are
   the deliverable.

A run with a backlog resumes from it: re-verify the deferred rows, promote what is still
valid, and continue the sequence. It does not re-scan from scratch and does not re-litigate
what the previous run rejected — that is what step 2 keeps alive. A from-scratch re-run
earns its cost only after the code has changed again or after a long interval.

## Notes files, at a glance

| file | content | rule |
| --- | --- | --- |
| `00-baseline.md` | scope, gate, build, pre-existing failures | written first, never edited |
| `01-inventory.md` | the concept map: area → concept → verdict | ≤120 lines for the whole repo |
| `02-findings.md` | dead · repeated · complex · oversized · magic · untyped · boundary · shape · `?` | ≤200 lines; split rather than grow |
| `03-reference.md` | canonical shape per concept to unify | one section per concept |
| `04-plan.md` | ordered checkbox rows, exact anchors and checks, then the `deferred` section | phase 3 reads the T rows only; the next run starts from `deferred` |
| `05-do-not-touch.md` | kept complexity, reason, verify command | append-only |
| `06-progress.md` | one line per executed row | append-only |

Notes are working state, not a deliverable: they are git-excluded, and the durable output
is the commits. At close-out (phase 4) the directory is deleted after its durable bits are
folded into code comments and the PR or a docs note.

## What not to do

- Do not refactor outside the scope because the file is in front of you.
- Do not rename, move, and simplify in the same change.
- Do not add an abstraction to remove duplication when inlining both sites, or keeping the
  duplication, is simpler. An abstraction with one caller is a cost, not a saving.
- Do not extract a function used once into a shared module, and do not split a cohesive
  class because it is long.
- Do not move business logic into a barrel, and do not let a barrel become the module's
  only public surface if it re-exports everything blindly.
- Do not delete "unused" code without the zero-hits proof, and never delete tests,
  migrations, configs, or public API on the strength of "nothing calls it" alone.
- Do not unify two things just because they look alike, and do not add a parameter that
  keeps both old behaviours alive.
- Do not replace a comment that records a reason with a cleaner-looking abstraction — the
  abstraction may be slower.
- Do not let a scout paste code into the notes; conclusions with `path:line` only.
- Do not micromanage an apply sub-agent that was given a clear intent — but never skip
  reading its diff.
- Do not plan more rows than the run can do well; the rest is deferred with a reason, not
  half-executed.
- Do not re-explore what a previous run rejected or deferred: verify the backlog against
  the current code and continue the sequence.
- Do not delete the notes before persisting their reasons.
- Do not let the notes drift from the code: if a row is edited, the notes are edited in
  the same step.
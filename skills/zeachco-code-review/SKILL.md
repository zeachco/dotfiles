---
name: zeachco-code-review
description: >
  Review code in Zeachco's style: readable, simple, precise, fast, resilient, and
  pleasant to change. Use for pull-request and diff reviews. Builds on the review
  threads already on the PR instead of repeating them, proposes a simpler shape (code
  or pseudo code) when the surrounding code is messy, even outside the diff, and hands
  every finding to a devil's-advocate sub-agent before posting. Nits and questions are
  the exception: a nit needs a real cost, a question needs context the code cannot supply.
---

# Code review runbook

Review for the code that should exist, not only whether the diff works: easy to
understand, hard to misuse, fast enough in real conditions, resilient, cheap to change.

**Comment rules.** Before you write a finding, load the skill `zeachco-github-comments`
(or read `../zeachco-github-comments/SKILL.md`, next to this skill's directory). It
holds the `🤖` label and its kinds, the voice, the confidence rules, the Agent context
block, the Review run block and the `gh` commands. This runbook calls it "the comment
rules" and does not repeat it.

## 0. Invocation

Arguments: zero or more PR numbers, and an optional `--dry-run`.

- No number: the PR of the current branch (`gh pr view --json number`).
- Several numbers: review each one in turn, same rules, one report per PR.
- `--dry-run`: post nothing on GitHub. Print to the terminal what would have been
  posted, per PR: the §1 skip verdict or the review body with its Review run block,
  and each inline finding as `path:line 🤖 kind: …`, followed by its Agent context
  block (both blocks are in the comment rules). Everything else in this runbook runs
  as usual, the §5 challenge included.

## 1. Establish the frame

Before commenting, know the problem being solved, the intended vs existing behavior,
what is affected (apps, APIs, data, environments), and the lifecycle: new code,
migration, refactor, temporary bridge, legacy scheduled for removal, or a deliberately
blackboxed component. Do not impose architectural preferences without this frame.

Then read what is already on the PR so the review adds to it:

```bash
gh api "repos/$OWNER/$REPO/pulls/$N/comments" --paginate \
  --jq '.[] | "\(.path):\(.line // .original_line) \(.user.login): \(.body | split("\n")[0])"'
gh api "repos/$OWNER/$REPO/issues/$N/comments" --paginate \
  --jq '.[] | "\(.user.login): \(.body | split("\n")[0])"'
gh api "repos/$OWNER/$REPO/pulls/$N/reviews" \
  --jq '.[] | select(.body != "") | "\(.user.login): \(.body | split("\n")[0])"'
```

Keep the list of (file, line, concern) already raised, and who raised it. A concern a
teammate already posted is theirs: do not re-raise it in other words, on a nearby line,
or as a question. Something to add to that thread (a second call site, a repro, a
bound) is a reply there, not a new comment, and only when it changes the outcome. New
comments go where nobody has looked.

Then decide whether the PR needs this review at all:

```bash
gh api "repos/$OWNER/$REPO/pulls/$N/reviews" \
  --jq '[.[] | select(.state == "APPROVED") | .user.login] | unique'
gh pr view "$N" --json reviewRequests,reviewDecision
```

With two or more approvals from distinct humans, and nothing that asks for my input
(no review request naming me or my team, no thread that mentions me, no open
`blocking` thread, no question left unanswered that I can answer), the PR is covered:
stop here with a one-line verdict, `skip: N approvals, nothing waiting on me`. When a
quick read still turns up a `blocking` finding, post that one finding alone, after §5.
Outside `--dry-run`, if a request for my review is pending on such a PR, approve with a
one-line body (`covered by <reviewers>, no new finding`) instead of adding a third
review nobody asked for.

## 2. Review in this order

**Correctness and precision.** Names, types, interfaces, schemas, defaults, boundaries
exact? Correct for empty, null, malformed, duplicate, stale, partial input? Errors
handled intentionally? Timeout, retry, ordering, idempotency, concurrency right?
Compatibility preserved where it must be?

**Readability and simplicity.** Understandable at first reading? Names say intent, not
history? Control flow obvious, not hidden behind indirection or state? Each abstraction
earning its place? Comments explain *why*? Prefer the smallest design that makes
behavior obvious; avoid both needless abstraction and needless duplication.

Look beyond the diff. When the surrounding code is chaotic (tangled conditionals, state
threaded through helpers, one function that validates, looks up, filters and formats),
name a simpler shape and sketch it (§4). A mess without an alternative is not actionable.

**Performance.** Unnecessary work, calls, allocations, logging, bundle size, latency,
cost? Behavior at realistic scale, not fixture scale? Caching, batching, retry limits
correct, not merely present? Any loop, fallback, poll or observer that can go unbounded?
Ask for a measurement when it matters; do not accept "should be fine".

**Resilience and operability.** What happens when a dependency or config is missing or
misbehaves? Diagnosable through logs/metrics without leaking secrets or adding noise?
Safe rollout, flag, migration order, rollback? Any silent data loss or corrupted state?
Credentials, permissions, validation, destructive operations safe?

**Maintainability.** Does this make the next change faster and safer, or add a special
case? Does it leave a clearer boundary, smaller module, better test? Workarounds named
with an exit path? Unrelated cleanup obscuring the change? Should refactor, migration,
infra and behavior changes be split?

## 3. Lifecycle exceptions

Relax the bar deliberately, and say why, when:

- **Superseded soon:** minimum safe change, document the debt, add none.
- **Blackboxed or isolated:** protect the boundary and contract; leave internals alone.
- **Legacy scheduled for removal:** minimize blast radius, improve the removal path
  rather than polishing the dead end.

## 4. Make useful comments

Every finding carries: location, problem, consequence (who, under what condition),
smallest improvement, and its kind (comment rules §1). These are things the comment must contain, not
a form to fill in order. Separate correctness from preference. Praise is rare: only for
something not commonly seen in the field. No list of style opinions once the real risks
are covered.

### Voice and confidence

Write each finding and the review body in the voice of the comment rules
(`zeachco-github-comments` §2), and make each finding sound as sure as its evidence,
and no more (§3 there). The examples are in the comment rules.

Nits and questions are rare. Resolve them yourself first:

- **question**: only for intent that the code, tests, PR description, commits, linked
  issue and existing threads cannot settle. If the answer is implied, do not ask. If you
  ask, say what you checked. Never disguise a preference or an unsure finding as a
  question: it survives §5 as what it is, or it is dropped.
- **nit**: only when leaving it costs something concrete (a misleading name, a stale
  usage line that will be copied, a typo in a visible string). Formatting, ordering and
  wording that reads fine are never posted. More than one nit per review means some go.
- A nit or question as the sole comment on a sound PR: post nothing.

Useful forms:

- "Can we make this direct? I have to go through `<abstraction>` to understand `<behavior>`."
- "What happens when `<edge case>`? Please add a test or explain the fallback." (only
  when the code and tests do not already answer it)
- "This adds `<cost>` per `<item>`; can we measure or bound it?"
- "Can we split the refactor from the behavior change so rollback and review stay clear?"
- "I would prefer `<cleaner design>`, but given `<lifecycle>` the smaller change is
  right. Please record the follow-up."
- For chaotic code, offer the shape, not just the complaint. A few lines that show the
  direction, not compiling code:

  "I think this is clearer extracted and composed, roughly:

  ```ts
  const result = await pipe(input, validate, applySettings, format)
  ```

  Would that fit here, or is there a constraint I'm not seeing?"

  In this PR when small and inside the changed code, otherwise a recorded follow-up.
  It is a `preference`, never `blocking`; a question only when a real constraint may
  exist that you could not find. §3 applies: no shape proposals on code leaving soon.

## 5. Challenge every finding before posting

A finding is a claim, and its author is the wrong person to check it. Every finding,
blocking through nit, questions and thread replies included, goes to a fresh sub-agent
(Claude Code `Agent`, pi `agent`, Codex/opencode task tool) whose only job is to
disprove it. Launch one per finding, all at once. The brief is self-contained: where the
code is, the finding as it would be posted, the instruction to disprove it, the output
contract. Do not pass your reasoning: handed the argument, an agent confirms it; handed
the claim and the code, it looks for what the claim missed.

```
You are the devil's advocate for one code-review finding. Your job is to prove it wrong.

Repo: <absolute path>, PR #<N>, head <SHA> (read the PR head: `git show <SHA>:<path>`,
`gh pr diff <N>`, `gh pr view <N>`).

Finding, as it would be posted:
  <path>:<line>
  🤖 <kind>: <problem / consequence / smallest improvement>

Assume the finding is wrong and look for what makes it so: a guard, type, default,
caller contract, test, migration order, config, or documented intent the reviewer
missed. Read the surrounding code, callers, tests and PR description; use git
log/blame when history matters. Argue only from what the code does, not style. If you
cannot disprove it, say what makes it real: the triggering condition, a repro, another
affected call site, a bound, a cost.

Reply ONLY in this form:
- Verdict: FALSE | HOLDS
- Evidence: file:line references and what each does (required for both verdicts)
- Sharper: what makes the problem clearer than the finding states, or "none"
- Kind: keep | <blocking|non-blocking|preference|nit|question> — only when the
  evidence changes the consequence, with why
```

Apply the verdicts:

- **FALSE**: verify the cited evidence. If it checks out, drop the finding; do not
  soften it into a question to keep it alive. If it does not, the finding stands.
- **HOLDS, sharper**: fold in the condition, repro, second call site or cost. More
  precise, not longer. Change the kind when the consequence changes (reachable in
  production: up to `blocking`; only from a fixture: down to `nit`/`non-blocking`).
- **HOLDS, nothing new**: post as written.

The sub-agent's evidence is for your decision, not for the finding text. Do not paste
its repro list into the finding: keep the one fact that proves the problem.
The rest of the evidence goes in the Agent context block under the finding.

A HOLDS verdict does not make a finding certain. It sets the tone (comment rules §3): if
the evidence is a repro that ran, state the finding plainly. If the evidence is only
reading and reasoning, the finding stays a pointer, and says so.
- **No evidence** (agreed without reading, or errored): re-send once with a sharper
  brief; if it fails again, post unchanged and say in the review body it was not
  counter-checked.

Then prune: drop any surviving `nit` or `question` that does not clear the §4 bar. A
challenge proves a finding true, not that it is worth the author's time. The verdict is
built from what remains.

## 6. Deliver each finding on its diff line

Post the findings as the comment rules say (`zeachco-github-comments` §6): inline
review comments anchored to the exact line of the PR head, in one review submission.
Only these points are specific to a code review:

- Each finding takes one of the review kinds of the comment rules §1: `blocking`,
  `non-blocking`, `preference`, `nit`, `question`, `praise`. Never `self-review`.
- Each inline finding and each thread reply ends with its Agent context block (comment
  rules §4). Put there the §5 evidence that you verified.
- The review body is one to three sentences: the verdict, what is inline and how much
  it matters, and at most one thing to watch after merge. It is not a log of what was
  checked. It ends with the Review run block (comment rules §5). This includes the
  one-line approve body of §1. If the §5 sub-agents ran on a different model, the block
  has the `challenge: <model>` line.
- `event` stays `COMMENT` unless a formal request-changes is intended.
- Never re-raise a concern from the §1 list. With evidence to add, reply in that
  thread, with the kind of the finding and its Agent context block.

## 7. Finish

Before approving, confirm: intent and scope are clear; important behavior has evidence;
the code is understandable without needless navigation; failure, performance, rollout
and rollback are acceptable; debt is reduced or consciously bounded; every remaining
concern has an owner or explicit acceptance; every posted finding survived §5 with its
sharpening folded in; nothing repeats an open thread; every `nit` and `question` left
earned its place (§4); the final check of the comment rules (§7) passes.

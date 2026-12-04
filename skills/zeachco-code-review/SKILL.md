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

## 0. Invocation

Arguments: zero or more PR numbers, and an optional `--dry-run`.

- No number: the PR of the current branch (`gh pr view --json number`).
- Several numbers: review each one in turn, same rules, one report per PR.
- `--dry-run`: post nothing on GitHub. Print to the terminal what would have been
  posted, per PR: the §1 skip verdict or the review body with its Review run block
  (§6), and each inline finding as `path:line 🤖 kind: …`, followed by its Agent
  context block (§6). Everything else
  in this runbook runs as usual, the §5 challenge included.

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
smallest improvement, and its kind (§6). These are things the comment must contain, not
a form to fill in order. Separate correctness from preference. Praise is rare: only for
something not commonly seen in the field. No list of style opinions once the real risks
are covered.

### Voice

A tired human reads these comments between two other tasks. Write like a teammate who
read the code and talks to the author, not like a report.

- Talk to the author. Use "I" and "you": "I'd fix the comment at least", "you can skip…".
- Say the point first, in one sentence. Then the reason. Then the fix.
- Connect the ideas with "but", "so", "because". A row of short flat statements
  ("This is not always true. Each strip restarts the count.") reads like a machine.
  Let the sentence length follow the thought.
- Keep it short. Most findings fit in 2 to 4 sentences. Keep the one fact that proves
  the problem and drop the others. The other facts go in the collapsed Agent context
  block under the finding (§6), not in the finding.
- Do not list what you checked. No "CI is green, the 108 tests pass, I probed X, Y and
  Z". The author knows their CI. Mention a check only when it tells them something new.
- Use the words people use in review: "looks good", "not a blocker", "worth a look",
  "I'd rather". Contractions are fine.
- Do not go the other way either. No jokes, no cheerleading, no "Great work!", no
  exclamation marks, no emoji other than the `🤖` label.
- The words stay plain, because readers are not all native English speakers. Plain is
  not the same as choppy.

### Confidence

Sound as sure as you are, and no more. A reviewer who is sure about everything is not
believed about anything.

- **Obvious points: say them plainly.** A typo, a wrong name, a missing `await`, a
  stale comment, a line you can point at and anyone can see. No hedge.
- **Things you reasoned out: point, do not prove.** A missed step, an edge case, an
  assumption about how callers or data behave, an effect that goes through several
  functions. You read the code, you did not live with it, and the author knows things
  you do not. Tell the author where to look and why it caught your eye. Do not write
  it as a proven fact.
- Say how you know: "I ran it and got…", "I read it as…", "I did not check the
  callers", "I may be missing a guard somewhere". One short clause is enough.
- Use honest words for the unsure part: "I think", "it looks like", "as far as I can
  tell", "worth a look", "can you check that…". Use them once, on the part that is
  unsure. Do not hedge every sentence, and do not hedge what is obvious.
- The longer the chain of "then… so… which means…", the less sure the last step is.
  State the first step, which you saw, and offer the end of the chain as what could
  happen.
- Confidence and kind are separate. A `blocking` finding can be unsure: "if I read
  this right, it loses the write. Can you confirm before merge?" An unsure finding
  keeps its kind and its label. This is not the disguised question that the rule above
  forbids: it says openly what you saw and what you did not verify.

Overconfident:

> 🤖 non-blocking: Each such strip restarts the 3-paragraph count, and the next heading
> within 3 paragraphs is no longer a spot. With a strip in each hotel card, each strip
> pushes the gallery lower by at least 3 paragraphs.

Honest:

> 🤖 non-blocking: I think a tab strip with real fragment ids restarts the 3-paragraph
> count here. If so, pages with a strip in each hotel card would get the gallery much
> lower. I only tried one layout, so it is worth a look on a real page.

Example of an inline finding. Too robotic:

> 🤖 non-blocking: The comment says a tab strip links to a bare `#`. This is not always
> true. A tab strip with fragment ids (`href="#tab-rooms"`) passes `isInPageLinks` and
> the `link.hash !== ''` check, so the code reads it as a table of contents. Each such
> strip restarts the 3-paragraph count, and the next heading within 3 paragraphs is no
> longer a spot. In a test, a `#tab-rooms` and `#tab-food` strip after the intro gives
> no spot. The same layout with bare `#` links gives one. […]

Better:

> 🤖 non-blocking: The comment says tab strips link to a bare `#`, but a strip with
> `href="#tab-rooms"` gets through this check too. As far as I can tell the code then
> reads it as a table of contents and restarts the 3-paragraph count, so pages with a
> strip in each hotel card could get the gallery much lower. Worth a look on a real
> page. I'd fix the comment at least. If you want the code to match, skipping lists
> with `role="tab"` or `aria-controls` should do it.

Example of a review body. Too robotic:

> Approve. No blocking finding. One non-blocking note inline about tab strips. Checked
> at `0632df2`: CI is green, the 108 placement tests pass, and I probed nested lists,
> `<li><p>` items and the paragraph-gap path.

Better:

> Looks good, approving. One thing inline about tab strips, not a blocker. The gallery
> sits lower on pages with a contents list, so `placement_page_depth_screens` is worth
> a look after release.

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
its repro list into the finding: keep the one fact that proves the problem (§4 Voice).
The rest of the evidence goes in the Agent context block under the finding (§6).

A HOLDS verdict does not make a finding certain. It sets the tone (§4 Confidence): if
the evidence is a repro that ran, state the finding plainly. If the evidence is only
reading and reasoning, the finding stays a pointer, and says so.
- **No evidence** (agreed without reading, or errored): re-send once with a sharper
  brief; if it fails again, post unchanged and say in the review body it was not
  counter-checked.

Then prune: drop any surviving `nit` or `question` that does not clear the §4 bar. A
challenge proves a finding true, not that it is worth the author's time. The verdict is
built from what remains.

## 6. Deliver each finding on its diff line

Post findings as inline review comments anchored to the exact line of the PR head, in
one review submission. Each body starts with `🤖 ` then its kind, then the
finding, no other label:

- `🤖 blocking: …` must change before merge: incorrect behavior, data loss,
  security, broken rollout or rollback.
- `🤖 non-blocking: …` worth fixing, not a merge condition. If it matters, the
  first sentence says so.
- `🤖 preference: …` design or style the author may decline; always with the
  why, or not posted.
- `🤖 nit: …` rare: a small thing with a concrete cost. Say why, or leave it out.
- `🤖 question: …?` rare: intent nothing on the PR could settle. Name what you
  checked; end with a question mark.
- `🤖 praise: …` rarely.

### Agent context

Every inline comment, thread replies included, ends with a collapsed block named
`Agent context`. The finding above it stays short. The block holds the context of the
search, for the author who wants to verify the finding:

- what you read or ran, with `path:line` and the short SHA;
- the evidence from the §5 sub-agent that you verified: the triggering condition, the
  repro, other call sites, the measured numbers;
- what you did not check.

```markdown
🤖 non-blocking: <the finding, 2 to 4 sentences>

<details>
<summary>Agent context</summary>

- Read (`src/x.ts:53` at `0632df2`):
  - `isInPageLinks` accepts any `href` that starts with `#`, so `#tab-rooms` passes.
  - `link.hash !== ''` at `src/x.ts:61` is the only other guard.
- Ran: a `#tab-rooms` and `#tab-food` strip after the intro gives `0` spots. The same
  layout with bare `#` links gives `1`.
- Not checked: how many live pages have a strip with fragment ids.

</details>
```

Rules for the block:

- Keep one blank line after `<summary>…</summary>` and one before `</details>`. Without
  them GitHub does not render the markdown inside.
- Write facts, not a story: short bullets, exact values in backticks, one fact for each
  bullet. The §4 Voice rules apply to the finding, not to the block.
- Put only what you saw or what you verified from the sub-agent. A fact you did not
  verify goes under "Not checked", or is left out.
- Do not repeat the finding. Do not add a new problem: a new problem is a new finding.
- If a later push or reply makes a fact wrong, edit the comment: strike the old fact
  with `~~…~~`, add the date and the reason, and add the new fact.
- The review body has no Agent context block. It has its own block: Review run (below).

The review body has no emoji prefix. It is one to three sentences in the §4 voice: the
verdict, what is inline and how much it matters, and at most one thing to watch after
merge. It is not a log of what was checked.

### Review run

Every review body ends with a collapsed block named `Review run`. It tells the author
which model made the review, so they know how much weight to give it. This includes
the one-line approve body of §1.

```markdown
Looks good, approving. One thing inline about tab strips, not a blocker.

<details>
<summary>Review run</summary>

- model: `qwen3.8 27b`
- effort: `xhigh thinking`
- runner: `local`

</details>
```

- `model`: the exact model name or ID of this session, as the harness reports it.
- `effort`: the reasoning effort and thinking mode of this session (`low`, `medium`,
  `high`, `xhigh`, `max`, with `thinking` when thinking is on).
- `runner`: who serves the model: `anthropic`, `openai`, `openrouter`, `local`, or
  the name of another provider.
- Write only what the session tells you (system prompt, environment, harness config).
  Do not guess. If you do not know a value, write `unknown`.
- If the §5 sub-agents ran on a different model, add one line: `challenge: <model>`.
- The same blank-line rule applies: one after `<summary>…</summary>`, one before
  `</details>`.
- Only the review body has this block. Inline comments and thread replies do not.

Anchoring:

- `SHA=$(gh pr view "$N" --json headRefOid -q .headRefOid)`. Take line numbers from the
  PR head, never the working tree: `git show HEAD:<path> | grep -n '<anchor>'`, and
  confirm the line is inside a RIGHT-side hunk.
- Anchor on the introduced line, not nearby context. `start_line`/`line` only when a
  span reads better whole.
- Verify after posting: REST can report `line: null`; GraphQL is authoritative
  (`reviews(last:1){comments{nodes{path line}}}`).
- Never re-raise a concern from the §1 list. With evidence to add, reply in that thread:
  `gh api "repos/$OWNER/$REPO/pulls/$N/comments/$ID/replies" -f body='🤖 non-blocking: …'`,
  with its Agent context block too.

```bash
gh api "repos/$OWNER/$REPO/pulls/$N/reviews" -X POST --input - <<JSON
{
  "commit_id": "$SHA",
  "event": "COMMENT",
  "body": "<verdict, what is inline, in the §4 voice>\n\n<details>\n<summary>Review run</summary>\n\n- model: `<model>`\n- effort: `<effort>`\n- runner: `<runner>`\n\n</details>",
  "comments": [
    { "path": "src/x.ts", "line": 53, "side": "RIGHT",
      "body": "🤖 non-blocking: <the point, why it matters, the smallest fix, in the §4 voice>\n\n<details>\n<summary>Agent context</summary>\n\n- <what was read or run, what was not checked>\n\n</details>" },
    { "path": "src/y.ts", "line": 12, "side": "RIGHT",
      "body": "🤖 blocking: <what breaks, when, the fix, in the §4 voice>\n\n<details>\n<summary>Agent context</summary>\n\n- <…>\n\n</details>" }
  ]
}
JSON
```

`event` stays `COMMENT` unless a formal request-changes is intended.

## 7. Finish

Before approving, confirm: intent and scope are clear; important behavior has evidence;
the code is understandable without needless navigation; failure, performance, rollout
and rollback are acceptable; debt is reduced or consciously bounded; every remaining
concern has an owner or explicit acceptance; every posted finding survived §5 with its
sharpening folded in; nothing repeats an open thread; every `nit` and `question` left
earned its place (§4); each finding sounds as sure as its evidence, and no more (§4);
each inline comment ends with its Agent context block (§6); the review body ends with
its Review run block (§6).

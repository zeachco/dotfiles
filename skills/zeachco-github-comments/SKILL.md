---
name: zeachco-github-comments
description: >
  The one way an agent writes and posts a comment on GitHub: the `🤖` label and its
  kinds, the voice, how sure to sound, the collapsed Agent context block, the Review
  run block that names the model, and the `gh` commands for inline comments, thread
  replies and review bodies. Use before you post any pull-request review, inline
  comment, thread reply or top-level comment. The skills zeachco-code-review,
  zeachco-pr-replies and zeachco-pr-documentation follow these rules and do not
  repeat them.
---

# GitHub comment rules

These rules say how a comment looks and how it is posted. The skill that sent you here
says what the comment is about. If that skill and these rules disagree on format, these
rules win.

A comment is one of:

- **inline comment**: anchored to a line of the diff;
- **thread reply**: an answer in an existing inline thread;
- **top-level comment**: on the PR conversation, with no line;
- **review body**: the text of a review submission.

The PR description is not a comment. It takes no label and no block.

## 1. Label

Every inline comment, thread reply and top-level comment starts with `🤖 `, then its
kind, then `: `, then the text. The label tells the reader that an agent wrote the
comment, and how much weight the comment asks for. Use no other prefix.

| label | use it when | meaning |
| --- | --- | --- |
| `🤖 blocking: …` | you review code | Must change before merge: incorrect behavior, data loss, security, broken rollout or rollback. |
| `🤖 non-blocking: …` | you review code | Worth fixing, not a merge condition. If it matters, the first sentence says so. |
| `🤖 preference: …` | you review code | Design or style the author may decline. Always with the why, or not posted. |
| `🤖 nit: …` | you review code | Rare: a small thing with a concrete cost. Say why, or leave it out. |
| `🤖 question: …?` | you review code | Rare: intent nothing on the PR could settle. Name what you checked. End with a question mark. |
| `🤖 praise: …` | you review code | Rare: something not commonly seen in the field. |
| `🤖 self-review: …` | you speak for the author of the PR | You document a line of the PR, or you answer a review thread on it. |

The review body has no label. Its Review run block (§5) shows that an agent wrote it.

`🤖` is the only emoji. Use it one time, in the label. Use no other emoji in a comment,
a block or a review body.

## 2. Voice

A tired human reads these comments between two other tasks. Write like a teammate who
read the code and talks to the other person, not like a report.

- Talk to the person. Use "I" and "you": "I'd fix the comment at least", "you can skip…".
- Say the point first, in one sentence. Then the reason. Then the fix or the next step.
- Connect the ideas with "but", "so", "because". A row of short flat statements
  ("This is not always true. Each strip restarts the count.") reads like a machine.
  Let the sentence length follow the thought.
- Keep it short. Most comments fit in 2 to 4 sentences. Keep the one fact that proves
  the point and drop the others. The other facts go in the Agent context block (§4).
- Do not list what you checked. No "CI is green, the 108 tests pass, I probed X, Y and
  Z". The author knows their CI. Mention a check only when it tells them something new.
- Use the words people use in review: "looks good", "not a blocker", "worth a look",
  "I'd rather". Contractions are fine.
- Do not go the other way either. No jokes, no cheerleading, no "Great work!", no
  exclamation marks.
- The words stay plain, because readers are not all native English speakers. Plain is
  not the same as choppy.

Example of an inline comment. Too robotic:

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

## 3. Confidence

Sound as sure as you are, and no more. A writer who is sure about everything is not
believed about anything.

- **Obvious points: say them plainly.** A typo, a wrong name, a missing `await`, a
  stale comment, a line you can point at and anyone can see. No hedge.
- **Things you reasoned out: point, do not prove.** A missed step, an edge case, an
  assumption about how callers or data behave, an effect that goes through several
  functions. You read the code, you did not live with it, and the other person knows
  things you do not. Say where to look and why it caught your eye. Do not write it as
  a proven fact.
- Say how you know: "I ran it and got…", "I read it as…", "I did not check the
  callers", "I may be missing a guard somewhere". One short clause is enough.
- Use honest words for the unsure part: "I think", "it looks like", "as far as I can
  tell", "worth a look", "can you check that…". Use them once, on the part that is
  unsure. Do not hedge every sentence, and do not hedge what is obvious.
- The longer the chain of "then… so… which means…", the less sure the last step is.
  State the first step, which you saw, and offer the end of the chain as what could
  happen.
- Confidence and kind are separate. A `blocking` comment can be unsure: "if I read
  this right, it loses the write. Can you confirm before merge?" An unsure comment
  keeps its kind and its label. It is not a `question`: it says openly what you saw
  and what you did not verify.

Overconfident:

> 🤖 non-blocking: Each such strip restarts the 3-paragraph count, and the next heading
> within 3 paragraphs is no longer a spot. With a strip in each hotel card, each strip
> pushes the gallery lower by at least 3 paragraphs.

Honest:

> 🤖 non-blocking: I think a tab strip with real fragment ids restarts the 3-paragraph
> count here. If so, pages with a strip in each hotel card would get the gallery much
> lower. I only tried one layout, so it is worth a look on a real page.

## 4. Agent context

Every inline comment, thread reply and top-level comment ends with a collapsed block
named `Agent context`. The text above it stays short. The block holds the context of
the work, for the reader who wants to verify the comment:

- what you read or ran, with `path:line` and the short SHA;
- the evidence you verified: the triggering condition, the repro, other call sites,
  the measured numbers;
- what you did not check.

```markdown
🤖 non-blocking: <the comment, 2 to 4 sentences>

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
  bullet. The Voice rules (§2) apply to the comment, not to the block.
- Put only what you saw, or what you verified from a sub-agent. A fact you did not
  verify goes under "Not checked", or is left out.
- Do not repeat the comment. Do not add a new point: a new point is a new comment.
- If a later push or reply makes a fact wrong, edit the comment: strike the old fact
  with `~~…~~`, add the date and the reason, and add the new fact.
- The review body has no Agent context block. It has the Review run block (§5).

## 5. Review run

Each pass of comments names the model that wrote it, one time, so the reader knows how
much weight to give the pass. A pass is all the comments that one run of a skill posts
on one PR.

**If the pass has a review body**, the review body ends with a collapsed block named
`Review run`. This includes a one-line approve body. The inline comments and thread
replies of that pass do not repeat it.

```markdown
Looks good, approving. One thing inline about tab strips, not a blocker.

<details>
<summary>Review run</summary>

- model: `qwen3.8 27b`
- effort: `xhigh thinking`
- runner: `local`

</details>
```

**If the pass has no review body** (thread replies or a top-level comment posted
alone), each comment of the pass ends its Agent context block with one bullet:

```markdown
- Run: model `qwen3.8 27b`, effort `xhigh thinking`, runner `local`
```

The values:

- `model`: the exact model name or ID of this session, as the harness reports it.
- `effort`: the reasoning effort and thinking mode of this session (`low`, `medium`,
  `high`, `xhigh`, `max`, with `thinking` when thinking is on).
- `runner`: who serves the model: `anthropic`, `openai`, `openrouter`, `local`, or
  the name of another provider.
- Write only what the session tells you (system prompt, environment, harness config).
  Do not guess. If you do not know a value, write `unknown`.
- If sub-agents on a different model checked the comments, add one line:
  `challenge: <model>`.
- The same blank-line rule applies: one after `<summary>…</summary>`, one before
  `</details>`.

## 6. Post

Put each comment on the code it is about. An inline comment goes on the exact line. An
answer goes in the thread it answers. A top-level comment is only for a verdict on the
whole PR, or for something that has no line.

Post all new inline comments of a pass in one review submission:

```bash
gh api "repos/$OWNER/$REPO/pulls/$N/reviews" -X POST --input - <<JSON
{
  "commit_id": "$SHA",
  "event": "COMMENT",
  "body": "<review body, in the §2 voice>\n\n<details>\n<summary>Review run</summary>\n\n- model: `<model>`\n- effort: `<effort>`\n- runner: `<runner>`\n\n</details>",
  "comments": [
    { "path": "src/x.ts", "line": 53, "side": "RIGHT",
      "body": "🤖 non-blocking: <the point, why it matters, the smallest fix>\n\n<details>\n<summary>Agent context</summary>\n\n- <what was read or run, what was not checked>\n\n</details>" },
    { "path": "src/y.ts", "line": 12, "side": "RIGHT",
      "body": "🤖 blocking: <what breaks, when, the fix>\n\n<details>\n<summary>Agent context</summary>\n\n- <…>\n\n</details>" }
  ]
}
JSON
```

`event` stays `COMMENT` unless the calling skill says to approve or to request changes.

Anchoring:

- `SHA=$(gh pr view "$N" --json headRefOid -q .headRefOid)`. Take line numbers from the
  PR head, never the working tree: `git show "$SHA":<path> | grep -n '<anchor>'`, and
  confirm the line is inside a RIGHT-side hunk.
- Anchor on the introduced line, not nearby context. `start_line`/`line` only when a
  span reads better whole.
- Verify after posting: REST can report `line: null`; GraphQL is authoritative
  (`reviews(last:1){comments{nodes{path line}}}`).

Thread reply:

```bash
gh api "repos/$OWNER/$REPO/pulls/$N/comments/$ID/replies" -f body='🤖 <kind>: …'
```

Top-level comment:

```bash
gh pr comment "$N" --body-file - <<'MD'
🤖 <kind>: …
MD
```

Do not open a new inline comment on a point that an open thread already holds. Reply
in that thread.

## 7. Final check

Before you post, confirm:

- each inline comment, thread reply and top-level comment starts with `🤖 <kind>: `,
  and the kind is in the §1 table;
- `🤖` is the only emoji;
- each comment says its point first and sounds as sure as its evidence, and no more;
- each inline comment, thread reply and top-level comment ends with its Agent context
  block;
- the pass names its model one time: in the Review run block of the review body, or in
  the `Run` bullet of each comment when there is no review body;
- each inline comment is anchored to a line of the PR head.

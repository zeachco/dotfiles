---
name: zeachco-pr-documentation
description: >
  Document a pull request so another engineer can understand the intent, scope,
  tradeoffs, evidence, risks, and safe rollout. Use when writing or updating a PR.
---

# PR self-documentation runbook

The description is part of the change. Make it precise enough that a reviewer can
understand the behavior without reconstructing the whole history, while keeping it
short enough to remain readable and current.

## Write these answers

### Context and intent

- What problem or request caused this change?
- Who or what is affected?
- What evidence shows the problem exists?
- What is the desired behavior?

### Scope

- What changed, and in which apps, packages, services, APIs, or environments?
- What is deliberately not changing?
- Are there migrations, dependencies, feature flags, compatibility constraints, or
  generated files?
- Is this a refactor, behavior change, temporary bridge, isolated component, or
  legacy code on the way out?

### Design and tradeoffs

- Why this design instead of the obvious alternatives?
- How does it preserve readability, simplicity, precision, performance, resilience,
  and maintainability?
- What tradeoff or technical debt is being accepted, and why is it appropriate now?

### Evidence

- Which commands, tests, CI jobs, benchmarks, browsers, devices, or environments
  were used?
- What were the results?
- What was not tested, and what pre-existing failures remain?
- What observable result proves the change works?

### Safety

- What can fail or degrade?
- How is it rolled out, monitored, disabled, migrated, and rolled back?
- Who owns the follow-up or remaining debt?

### Reviewer focus

Give reviewers a short list of the decisions or risks that deserve attention. Do not
ask for a generic “please review”; point them to the difficult parts.

## Preferred structure

```md
## Context
- Problem/request:
- Affected users or systems:
- Evidence/root cause:

## Goal and non-goals
- This PR will:
- This PR will not:

## Change and scope
- Affected apps/packages/services:
- Behavior/API/schema/config changes:
- Dependencies, flags, migrations, compatibility:

## Design and tradeoffs
- Why this approach:
- Alternatives rejected:
- Intentional debt or lifecycle exception:

## Acceptance criteria
- Given [condition], [observable result] should happen.
- Success metric:

## Testing and evidence
- Automated commands and results:
- Manual/browser/device/environment checks:
- Performance or before/after evidence:
- Not tested / known failures:

## Reviewer focus
1. [specific decision or risk]
2. [edge case, performance, resilience, or compatibility concern]

## Release safety
- Rollout/feature flag:
- Migration order:
- Monitoring/alerts:
- Rollback/off-switch:
- Owner and follow-up:

## Links
- Issue/spec/design:
- Related PRs/dashboards/demos:
```

## Deliver on the diff, not in a summary

The description stays the source of truth for intent, scope, evidence, and rollout.
Every *comment* is delivered as an inline PR review comment anchored to the line it
documents, so the reader meets the explanation at the code:

- Follow the comment rules: load the skill `zeachco-github-comments` (or read
  `../zeachco-github-comments/SKILL.md`, next to this skill's directory). It holds the
  label, the voice, the Agent context block, the Review run block and the `gh`
  commands. This runbook does not repeat it.
- The kind is `self-review`: each comment body starts with `🤖 self-review: `.
- Anchor each block to the line or file it explains: design/tradeoffs on the
  implementation, evidence on the tests, an accepted limitation on the code that
  accepts it. Use the PR head commit and RIGHT-side line numbers.
- Keep inline comments short; the long-form structure above belongs in the PR
  description, not duplicated inline.
- Context, release safety, and links have no natural line: keep those in the
  description or the review body, not as floating comments.
- Post all the comments in one review submission (comment rules §6). The review body
  says in one or two sentences what the inline comments document, and ends with the
  Review run block that names the model (comment rules §5).

## Keep it current

When review changes the design, update the main description so it describes the
code that will actually merge. Add a small update note only when the history is
useful:

```md
### Update — <date or commit>
- Decision:
- Evidence:
- Remaining risk:
- Follow-up:
```

Remove stale alternatives, abandoned plans, generated noise, and claims that are no
longer true. Do not bury an important decision only in a comment.

## Lifecycle exceptions

If the project will be superseded, is deliberately blackboxed/isolated, or is
legacy code scheduled for removal, say so explicitly. Document the minimum safe
scope, the preserved contract, and the debt or exit path. Do not use lifecycle as an
excuse to omit correctness, security, or operational risk.

## Quality bar

The description should let a new reviewer answer:

- What is this for?
- What exactly changes?
- Why is it simple and understandable enough?
- What could be slow, fragile, or expensive?
- How was it proven?
- What remains unknown?
- How do we undo or finish it safely?

Never invent tests, metrics, approvals, links, or rollout details. If something is
unknown, write that it is unknown and assign the next verification step.

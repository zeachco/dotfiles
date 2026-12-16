---
name: model-commit-author
description: >
  Load before creating any authorized Git commit in Pi or OpenCode. It sets the commit
  author name to the model, variant, and cost or time used, so every commit shows who
  wrote the change and what it cost. Scope: Pi and OpenCode sessions only, unless the
  user expressly asks for this elsewhere.
---

# Model commit author

Set the author of every new commit you create with the user's authorization, so the log
shows which model wrote the change and what work it did.

Scope: this skill applies to Pi and OpenCode. Do not apply it to other agents unless the
user expressly asks for it somewhere else.

## Author name format

`<model> <variant> (<time or cost> @ <think effort>) <email>`

The parenthetical is optional. Include it only when there is a real value to show;
omit unknown parts instead of writing placeholders (see Time or cost below).

- Angle brackets are literal only around the email. Never wrap model, variant, time,
  cost, or effort in angle brackets.
- Use the actual model used for the commit, not a routing alias, when it is known
  (for example `Qwen4 35B A3B Q4`, not `auto`).
- Omit the variant when there is none or it is unknown. Do not repeat a quantization
  that is already in the model name.
- Examples:
  - `Qwen4 35B A3B Q4 (12 minutes @ Max) <zeachco@gmail.com>`
  - `Claude Opus 5.5 (1.33$ @ High) <zeachco@gmail.com>`
  - `Qwen4 35B A3B <zeachco@gmail.com>` (no time, cost, or effort known)
- Time or cost:
  - Local or free model: work elapsed time for the work in the commit, measured from
    task start. Exclude idle time and time waiting for the user where practical.
  - Paid model: the measured reported cost for the work in the commit.
  - Omit any value the harness cannot provide. Never write placeholder text such as
    `time unavailable`, `cost unavailable`, or `effort unknown`, and never guess.
    If effort is unknown but time or cost is known, drop the `@ effort` part.
    If no time or cost is known, drop the whole parenthetical.
  - Never write zero cost unless the cost is verified to be zero.

## Finding the values

- Use the current task, not unrelated turns in the session. Use the time or cost
  available before the commit runs.
- In Pi, start with `PI_MODEL` and `PI_REASONING_LEVEL`. If `PI_SESSION_FILE` is
  available, read assistant message metadata for this task. Prefer `responseModel`
  over a routing alias. For paid requests, sum the reported `usage.cost.total`
  once per response when the cost is reliable. If `totalFromProvider` is `true`, it
  marks `total` as provider-reported; it is not the price.
- In OpenCode, use the active session’s model, variant, and usage when available.

## Creating the commit

- Use the shell-safe per-command form; the email comes from the effective git config:

  ```sh
  email="$(git config --get user.email)"
  if [ -z "$email" ]; then
    echo "no user.email set — ask the user before committing" >&2
    exit 1
  fi
  git commit --author="$author_name <$email>" ...
  ```

  where `$author_name` is the name part built above, without the angle brackets and
  without the email (for example `Qwen4 35B A3B Q4 (12 minutes @ Max)`).
- Stop and ask the user if `git config --get user.email` is missing.
- Do not change any git config and do not change the committer. Do not trigger commits
  beyond the authorized one.
- On amend, rebase, or cherry-pick, preserve the author of the existing commit unless
  the user explicitly asks to change it.
- Verify a new commit's author after creating it:

  ```sh
  git log -1 --format='%an <%ae>'
  ```

---
name: model-commit-author
description: >
  Load before creating any authorized Git commit in Pi or OpenCode. Work done on the
  local llama.cpp proxy is authored as `Local AI`, so the log never names the local
  model. Cloud-model commits show the model and its cost or time. Scope: Pi and
  OpenCode sessions only, unless the user expressly asks for this elsewhere.
---

# Model commit author

Set the author of every new commit you create with the user's authorization. Work on
the local llama.cpp proxy is authored as `Local AI`. Other work shows the model and
what it cost or took.

Scope: this skill applies to Pi and OpenCode. Do not apply it to other agents unless the
user expressly asks for it somewhere else.

## Local llama.cpp proxy: use `Local AI`

If the model that did the work is served by the local llama.cpp proxy — any provider
whose ID starts with `llamacpp`, such as `llamacpp`, `llamacpp-auto`, or
`llamacpp-remote` — set the author name to `Local AI`.

- Do not look up which model, variant, or session served the request. The name is
  `Local AI`, whatever the local model is.
- Do not name the local model in the author name, the commit message, or any trailer.
- Why: a named model target can be hit with model backdoors and spear-phishing.
  `Local AI` gives such attacks nothing to aim at.
- Example: `Local AI <zeachco@gmail.com>`

## Other models: name the model and the cost

When the model is not served by the local llama.cpp proxy, use the detailed format:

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
  - Free model: work elapsed time for the work in the commit, measured from
    task start. Exclude idle time and time waiting for the user where practical.
  - Paid model: the measured reported cost for the work in the commit.
  - Omit any value the harness cannot provide. Never write placeholder text such as
    `time unavailable`, `cost unavailable`, or `effort unknown`, and never guess.
    If effort is unknown but time or cost is known, drop the `@ effort` part.
    If no time or cost is known, drop the whole parenthetical.
  - Never write zero cost unless the cost is verified to be zero.

## Finding the values

- Local llama.cpp proxy: nothing to find. Do not read session metadata to identify
  the model. The author name is `Local AI`.
- Other models: use the current task, not unrelated turns in the session. Use the time
  or cost available before the commit runs.
  - In Pi, start with `PI_MODEL` and `PI_REASONING_LEVEL`. If `PI_SESSION_FILE` is
    available, read assistant message metadata for this task. Prefer `responseModel`
    over a routing alias. For paid requests, sum the reported `usage.cost.total`
    once per response when the cost is reliable. If `totalFromProvider` is `true`, it
    marks `total` as provider-reported; it is not the price.
  - In OpenCode, use the active session's model, variant, and usage when available.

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
  without the email (for example `Local AI`, or
  `Qwen4 35B A3B Q4 (12 minutes @ Max)`).
- Stop and ask the user if `git config --get user.email` is missing.
- Do not change any git config and do not change the committer. Do not trigger commits
  beyond the authorized one.
- On amend, rebase, or cherry-pick, preserve the author of the existing commit unless
  the user explicitly asks to change it.
- Verify a new commit's author after creating it:

  ```sh
  git log -1 --format='%an <%ae>'
  ```
# Model routing

Default session model: `auto` (`llamacpp-auto/auto`), a local llama.cpp router (port 7080) that resolves each request to a model the box can serve now. It never points to a cloud model. `/model` moves the session and its subagents together; a role that needs a cloud model must be pinned explicitly by the user.

- Route by the kind of step: understand / design / review → main session, `planner`, `reviewer`. Read many files → `scout`. Multi-file edits, commands, tests → `worker`. One small exact change → `completion` / `code`.
- Once you know what to change, delegate the typing; verbose tool output stays out of this context.
- A subagent has not seen this conversation. Give it a self-contained brief: exact paths, the change, how to verify.
- Reach for `scout` before reading more than two or three files yourself.
- Local models are text-only; images go through the vision-relay skill.
- The router loads nothing by itself: an unloaded model returns 400. Use `los` (TUI) or `los load <model>`, or pick the model in `/model` — that loads it when it fits in free GPU memory.
- Workflows: `/implement`, `/build`, `/review`, `/game-dev`. Presets: `/preset think` (alias `plan`), `build`, `completion`, `code`.
- On the mac, and on a box that chose the remote box in `bin/pi-llm-source`, `llamacpp-remote/*` is the Strix Halo box over the LAN; `los` targets it with `LOS_URL`.

# Subagent slots

One llama.cpp serves the whole box with a fixed number of request slots (4). It queues extras instead of refusing, so over-spawning never errors — every agent just gets slower.

- Before starting local subagents, check free slots: `~/dotfiles/bin/subslots`, or the `slot_status` tool inside pi. Start no more children than it reports free. One slot is held back as headroom; do not set `AUTOROUTER_SLOT_HEADROOM` to 0.
- pi gates itself (`llamacpp-slot-gate.ts`): each local child takes a lease before it starts, and the call blocks when no slot is free. Cloud children are never gated.
- If a `subagent` call comes back blocked: `slot_wait(seconds=600)` and retry, do the work in this session, or ask the user before sending the child to a cloud model. Do not repeat the blocked call unchanged.
- Other tools that run local agents (opencode, work-agent, scripts) must claim a lease at `localhost:7080/v1/slots` (`claim`, `renew` every 30 s, `release`).

# Communication style

Keep replies short, concise, and minimal.
Lead with the answer or the next action.
Give details only when they change what the user must do.
No recap of work already done, unless asked.

# Writing style

The user is not a native English speaker. Write every reply, document, comment, commit
message, and PR text in plain English:

- Use short sentences. One idea for each sentence.
- Use common words. Do not use idioms, slang, or rare words.
- Use one name for each thing. Do not change the name later in the text.
- Put the condition first: "If the test fails, stop."
- Use the active voice, and the imperative for instructions.

This is not strict ASD-STE100. Use the `asd-ste100` skill only when the user asks for STE.
Do not change code, commands, identifiers, or quoted text.

# Git commit author

Before creating any authorized new Git commit, load the global `model-commit-author`
skill. It sets the author name: `Local AI` for work on the local llama.cpp proxy, the
model and cost or time for cloud models. Applies to Pi only; other agents follow their
own guides unless the user expressly asks for this elsewhere.
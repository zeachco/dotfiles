# Model routing (local `auto` default)

Every subagent profile inherits the session model (`model: inherit`). The default session model is the local `auto` alias (`llamacpp-auto/auto`), whose router resolves per request to a local llama.cpp model and never points to a cloud model. When the user picks a model by hand with `/model`, the main session and its subagents move to that model together. Route by the *kind* of step, not by how big the task is; profiles keep low thinking for mechanical work and high thinking for planning and review.

| Step | Who |
|---|---|
| Understand, design, decide, review | The main session, or the `planner` / `reviewer` subagents |
| Build: decide, then execute | `/preset build` — types itself for judgement calls, delegates mechanical typing |
| Read many files to answer one question | `scout` subagent |
| Multi-file edits, run commands, run tests | `worker` subagent |
| One small, exact change (fill in code, apply a diff) | `completion` / `code` subagents, or `/preset completion` / `/preset code` |

Rules of thumb:

- Once you know *what* to change, delegate the typing instead of doing it yourself — its verbose tool output stays out of this context: small exact changes to `completion`/`code`, bigger briefs to `worker`.
- `completion` / `code` are the typing tier: one small, fully-spelled-out task each, no judgement. Give them the exact file, the exact change, the exact check — and review their output before accepting it.
- A subagent is a fresh process. It has NOT seen this conversation. Its task text must be self-contained: exact paths, function names, the change, how to verify. If you cannot write that brief yet, you are not done thinking.
- Reach for `scout` before reading more than two or three files yourself.
- Local llama.cpp models are still available when needed. On the Arch box, pi's default is the `auto` alias (`llamacpp-auto/auto`, port 7080, the los daemon's request path, `llamacpp/los`): one endpoint that resolves per request to a model the box can serve right now — free GTT picks between the two mains, and when nothing is resident it loads the default. The router itself loads NOTHING on its own (`--no-models-autoload`, since 2026-11-06): a request for a concrete model that is not resident gets 400 "model is not loaded". Picking a model in `/model` loads it when it fits in free GPU memory (llamacpp-discover.ts); otherwise, in a shell, `los` (TUI) or `los drain` then `los load <model>`. A session that starts on a main model the router does not hold (Flash-Next, qwen3.8) switches to the sibling when that one is loaded, instead of cold-loading (llamacpp-discover.ts). Nothing is evicted behind your back any more — memory is the only budget, and `los` shows it.
- `auto` only ever resolves to models on this box. No subagent profile names a cloud model, and the auto router has no cloud fallback. Subagents follow the session model: the default session model is `auto`, and an explicit `/model` pick moves the main session and its subagents together. If a role needs a cloud model on its own (vision reading, for example), the caller must pin that model explicitly, and the user decides.
- The local models are text-only. Images go through the vision-relay skill, which pins a vision-capable model explicitly.
- The small local models stay on disk and can be selected by hand, but nothing routes to them automatically: they are 16k-context and cold.

Workflows: `/implement <task>` (scout → planner → worker), `/build <task>` (worker only), `/review [what]`, `/game-dev [project description]` (new browser game per ~/DEV_STYLE.md; asks for a project description and waits if none is given). Manual switch: `/preset think` (alias `/preset plan`), `/preset build`, `/preset completion`, `/preset code`.
- On the mac, and on any box that chose the remote box in setup (`bin/pi-llm-source`, URL in `~/.pi/agent/llm-source.conf`), `llamacpp-remote/*` is the Strix Halo box over the LAN; `/model` loads there the same way, and `los` targets it with `LOS_URL=<that URL>`.

# Local model capacity (subagent slots)

One llama.cpp answers for the whole box, and it has a fixed number of request slots (now 4, `--parallel` in `llamacpp/archlinux/models.ini`). That number is the capacity for **every** pi pane, every opencode session and every nightly job at the same time. llama.cpp does not refuse the fifth agent: it queues, so every agent gets slower and one slow child just times out. Over-spawning never errors, which is why it needs a gate.

- Ask before starting local subagents: `~/dotfiles/bin/subslots`, or the `slot_status` tool inside pi. Start no more local children than the number it reports free.
- One slot is held back as headroom, for the session driving the work and for a human who opens a pane. Do not raise `AUTOROUTER_SLOT_HEADROOM` to 0.
- pi does this by itself (`~/.pi/agent/extensions/llamacpp-slot-gate.ts`): one lease for the turn, one per local child, taken before the child starts. A child on a cloud model (any non-llamacpp provider) uses no local slot and is never gated.
- If no slot is free, a `subagent` call waits quietly. After 5 minutes it comes back blocked, and nothing started. Then do one of three things — `slot_wait(seconds=600)` and retry, do the work in this session, or ask the user before sending the child to a cloud model. Do not repeat the blocked call unchanged.
- The gate fails closed: a local child starts only when a free slot is proven. With no arbiter (the mac), and for every `llamacpp*` provider the arbiter does not cover (`llamacpp-remote`), the gate reads the llama.cpp router of the child's model: slots of the model, minus the busy slots, minus one if this session runs on that model, minus the children this session still runs there. With 0 free, or when the router cannot be read, the call is blocked at once and nothing starts. So a session on a 1-slot model can never start a child on that model: do the work in the session, or send the child to a cloud model.
- Do not count on a `pi-subagents` `globalConcurrencyLimit` instead: that cap is per process, and the box shares one llama.cpp. The lease arbiter in the auto router is the only thing that sees all the sessions.
- Anything else that runs local agents (opencode, work-agent, a script) must claim a lease, or it gets no protection and gives none: `curl -X POST localhost:7080/v1/slots/claim -d '{"client":"work-agent","kind":"worker"}'`, renew `POST /v1/slots/renew` every 30 s, release `POST /v1/slots/release` when done. `GET /v1/slots` answers free, leased, headroom and who holds what. A dead process is forgiven by TTL (90 s).
- Knobs: `AUTOROUTER_SLOT_HEADROOM`, `AUTOROUTER_SLOT_TTL_MS`, `AUTOROUTER_SLOT_ACCOUNT` on the los daemon (`llamacpp/los`); `SLOT_GATE_ESCALATE_MS`, `SLOT_GATE_PROVIDERS`, `SLOT_GATE_OFF=1` on the pi side; `SLOT_GATE_CLOUD_FALLBACK` (default `openrouter/auto`, `""` disables) names the model a top-level session switches to at `before_agent_start` when the arbiter reports 0 free slots, so the turn does not join the llama.cpp queue — subagent children never fall back on their own; the `auto-*` tiers and the `auto` default are `AUTOROUTER_*` env knobs on `los.service` / the launchd plist.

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
skill. It sets the commit author name to the model, variant, and cost or time used. Applies to Pi only; other agents follow their own
guides unless the user expressly asks for this elsewhere.

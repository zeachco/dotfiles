# bin/

Standalone helper scripts. They are not on PATH — profiles and setup scripts invoke them by
absolute path (`$HOME/dotfiles/bin/…`), and a few are exposed as shell aliases
(`ai-say`, `listen`, `converse`, `gpu-cap`, `llamacpp-sync`, `llamacpp-audit`, `ccc`, `theme`,
`btfix`). Each script's header is its manual (knobs, install steps, why it exists).

| Script                 | What it does                                                                                                             | Platform        |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------ | --------------- |
| `theme-switch`         | Copies `themes/<name>` → `themes/current` and patches per-app settings (nvim, alacritty, herdr, btop, claude, codex, VS Code). `bin/theme-switch` or `theme <name>` | Cross-platform |
| `theme-auto`           | Makes the theme follow the macOS appearance: dark → `dracula`, light → `catppuccin-latte`. The launchd agent `com.zeachco.theme-auto` (`variants/osx/`, installed by `theme-auto install` from the osx setup) runs it when `.GlobalPreferences.plist` changes. It calls `theme-switch` only when the macOS mode changed, so a manual `theme <name>` stays until the next change. Log: `~/Library/Logs/theme-auto.log` | macOS |
| `herdr-config`         | Patches `~/.config/herdr/config.toml` in place (`ensure-keys` copies the `[keys]` table from `configs/herdr/keys.toml`, `sync-theme`, `set`, …) — Herdr's server rewrites the file, so the whole file is never templated. `git-clean` is the clean filter for the stowed macOS copy | Cross-platform |
| `llamacpp-sync`        | Rebuilds pi's / opencode's `llamacpp*`, `vllm*` and `openrouter` provider model defs from live `/v1/models` endpoints, preserving per-model tuning | Cross-platform |
| `pi-llm-source`        | Owns the machine-local choice of llama.cpp server for pi and opencode: `ask` (setup), `local`, `remote HOST[:PORT]`, `apply`, `show`, saved in `~/.pi/agent/llm-source.conf`. Remote mode points both clients at that box, fetches its model list, keeps known per-model tuning and hides the local providers. Needs only `jq` + `curl` (no Python) | Cross-platform |
| `claude-llamacpp`      | Starts Claude Code on the model llama.cpp serves now, through the router's Anthropic `/v1/messages` endpoint, with that model's real context window. With the auto router (`:7080`) it takes the current `auto` target and its per-slot window; without it, the loaded model with the most parameters. It never loads a model. Uses the router from `~/.pi/agent/llm-source.conf`, else `127.0.0.1:7070`. The alias `ccc`; `ccc --pick` chooses the model with fzf instead | Cross-platform |
| `llamacpp-audit`       | Read-only cross-check of `~/models` vs the INI presets vs the client configs; `--remote` also parses every GGUF and compares it to HF sizes | Cross-platform |
| `subslots`             | Answers "how many subagents can I start right now?" from the auto router's lease arbiter: total slots, leased, headroom, free, and who holds them (`pi:<pid>`, `work-agent`, `cron`…). A lease is held for as long as an agent lives, so unlike llama.cpp's `/slots` it counts agents, not requests in flight — an idle-between-calls agent still occupies its slot. `--watch` refreshes every 2 s, `--json` for scripts, `AUTOROUTER_URL` for another port. Read-only; needs `jq` | Local-LLM boxes |
| `listen`               | Streaming speech-to-text to stdout (faster-whisper in a venv; `mock` provider for tests)                                   | Linux (pulse) / macOS |
| `micd`                 | Resident microphone daemon: keeps ONE `listen` running, gates the stream behind wake phrases ("hey bob", "jarvis") into a timestamped buffer, and mirrors state in a tray icon. `micd query` reads the buffer, `micd status` shows CPU use, `micd ctl` drives it (record/mute/clear/status). Replaces `audio-mode` | Linux (StatusNotifier tray) |
| `ai-say`               | Local text-to-speech via Kokoro TTS (`KOKORO_VOICE` knob), through the `kokoro-serve` socket. Never loads the model itself: it speaks with the resident model when one is loaded, otherwise falls back to the system TTS (`say` on macOS, `espeak-ng`/`espeak` on Linux; `SAY_TTS` overrides, empty disables the fallback and restores the old exit-3 with `los-tts load`). `KOKORO_ALLOW_LOAD=1` opts in to loading, and also enables the in-process fallback for boxes without the daemon | Linux / macOS   |
| `kokoro-serve`         | Resident Kokoro daemon behind `$XDG_RUNTIME_DIR/kokoro-tts.sock` (`kokoro-tts.service`, installed by setup). ~1 GiB loaded; unload/reload from `los` (the `kokoro` row, `los-drain`, `los-tts`) without stopping it; `KOKORO_IDLE_SECONDS` for a sleep timer | Linux (systemd) |
| `converse`             | Push-to-talk voice loop: `listen` → opencode → `ai-say` in one terminal                                                       | Linux / macOS   |
| `audio-mode`           | **Retired — use `micd`.** Always-on listen + wake filter + receipt chime: runs `bin/listen` into a transcript, copies lines that start with "hey", "hello" or "jarvis" to a wake file (pi `/voice on` turns them into messages) and chimes for them. `--detach`, `--stop`, `--status`. Uses the OS default mic, never a hardcoded device | Linux / macOS   |
| `gpu-cap`              | Pin/release the iGPU shader clock (amdgpu DPM masking) via pkexec — global to the GPU, used to throttle llama.cpp         | Strix Halo only |
| `bt-controller-refresh`| Power-cycles the MT7925 Bluetooth controller on earbud disconnect (foreground watch mode; `--now` = alias `btfix`) | Linux (the Framework) |
| `llamacpp-fetch-missing` | Plans the full per-OS recipe, including heavy models, then offers every missing model in fzf. Only selected models are fetched; choices are per-run, not stored in `profile.toml`. In Herdr, `--ask --select-out` runs the picker in the visible pane and passes the exact recipe rows to the download workspace. `LOS_FETCH_YES=1` skips confirmation after selection, not the picker. | Local-LLM boxes |
| `dotfiles-job`         | One step of a parallel update (`sysupdate`, `llamacpp`, `models`, `profile`), run by `setup.sh` in its own Herdr workspace when the update starts inside Herdr; writes its exit code to the rc dir the main thread polls | Cross-platform |
| `dotfiles-stack`       | The optional-stack wizard behind `profile.toml` (machine-local opt-in, see `docs/ARCHITECTURE.md`). `setup` opens fzf with previews; `status`/`list` show the profile; `enable`/`disable <id>` edit it; `models` opens the per-run model download picker. Model choices are never saved. | Cross-platform |
| `dotfiles-update-cron` | Non-interactive `dotfiles_update` for the nightly work-agent task: the same guard as the interactive function (`variants/shared/_update_sync.sh`, non-interactive mode), plus a skip when origin/main has nothing new. Exit 0 = updated or skipped, 1 = fetch/reset failed. Invoked by absolute path from the work-agent task config, not from this repo. | Cross-platform |
| `phone`                | Uses an Android phone over USB adb as a webcam and/or second display (wlr-randr for the Hyprland gotchas)                  | Linux (Omarchy) |
| `ai-loop`              | Runs pi forever on one repo in a TUI: a progress line (run, branch, commits/cap, refactor pass, pi timer), a chat log, and a note input. Type a note and press Enter at any time (also while pi runs): it steers the next run, injected as `<USER>...note...</USER>`; `@<hash>` tags a past commit and is resolved to `@<short> (<subject>)`. Two or more queued notes become plan files in `specs/todo/`, committed as one spec commit, and the repo's AGENTS.md/CLAUDE.md get a section documenting the folder. Each loop gets a carte-blanche improvement prompt (55-minute cap), pauses 3 s, starts over. Before each run it checks the tree: if the previous run timed out it commits the leftovers, otherwise uncommitted changes stop the loop. Once at startup it lists the open issues you wrote or authorized (author or assignee is you, or the `todo` label) and passes them to every run as specs. An optional directive steers every run. At the 100-commit cap it opens a draft PR on a temp branch, has pi rewrite the description as a changelog, runs the zeachco-code-review skill on the PR, then stops. Ctrl+C stops the loop. Without a TTY it logs to stdout and the state log instead (no notes). The shell function `ai-loop` invokes this | Cross-platform (Python 3 + curses) |
| `qa-loop`              | The QA sibling of `ai-loop`: it imports ai-loop, so the TUI, the note steering, the tree check and the finalize PR are the same code, and runs it with a QA persona on any project. One pass: fix one open issue if one fits, then run the app, explore every flow as a first-time user with the browse MCP, and file every concern as a GitHub issue (label `qa`, created once when missing). On a web UI it resizes the viewport into several shapes (phone, tablet, laptop, desktop, via the browse MCP `setviewport` tool), follows a responsive web design skill when one is available, and notes the edge cases it finds. Without a URL argument, the first pass finds out how to run the app (README, package.json, Makefile, docker-compose), starts it, and records it in the project skill `.agents/skills/run-app/` — pi discovers that skill on every later pass, and the loop commits it before each tree check, so later iterations start faster. Refuses to start without gh, a git remote and gh auth, because concerns become issues. No refactor pass, no review skill at the cap. `QA_LOOP_*` knobs map onto the `AI_LOOP_*` ones. The shell function `qa-loop` invokes this | Cross-platform (Python 3 + curses) |

Voice pipeline install (one-time, per script header). `~/dotfiles/setup.sh`
provisions the `ai-say` runtime itself (venv, wheels, and the offline Kokoro model
cache) — the commands below are the manual equivalent when the setup cannot reach
a version manager for Python 3.11:

```sh
# listen
python3.11 -m venv ~/.local/share/listen-stt && ~/.local/share/listen-stt/bin/pip install faster-whisper numpy
# ai-say
python3.11 -m venv ~/.local/share/kokoro-tts && ~/.local/share/kokoro-tts/bin/pip install 'torch==2.5.1+cpu' --index-url https://download.pytorch.org/whl/cpu && ~/.local/share/kokoro-tts/bin/pip install kokoro soundfile 'transformers<4.50'
```

`kokoro-speak.py` and `kokoro-tts.service` are `ai-say` internals, not standalone
tools: `kokoro-speak.py` is the one-shot speaker the `ai-say` venv runs, and
`kokoro-tts.service` is the systemd unit that starts `kokoro-serve`.

## Tests

`ai-say` has a test suite: `python3 -B tests/ai-say/test_ai_say.py`. It runs against fake
`pactl`/`pw-play`/`espeak-ng` and a fake Kokoro daemon on a Unix socket, so no sound card
and no model are needed; it covers the gate, the system-TTS fallback, both Kokoro speech
paths, and the ducking state machine (owner election, overlap, stale repair, churn sweep,
SIGTERM cleanup).

The listen stack too: `python3 -B tests/listen/test_listen.py`. It covers the pieces the
two providers share (`listen_common.py`: the line counter, the correction parsing and the
one-pass correction engine), `micd`'s wake gate (phrase match, conversation windows, config
merge, what a line becomes), the mock provider's output contract, and the `micd query` /
`micd status` CLI — all against temp files and a fake HOME, so no microphone, no model and
no daemon are needed.

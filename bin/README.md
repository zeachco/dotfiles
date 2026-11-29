# bin/

Standalone helper scripts. They are not on PATH — profiles and setup scripts invoke them by
absolute path (`$HOME/dotfiles/bin/…`), and a few are exposed as shell aliases
(`say`, `listen`, `converse`, `gpu-cap`, `llamacpp-sync`, `llamacpp-audit`, `theme`,
`btfix`). Each script's header is its manual (knobs, install steps, why it exists).

| Script                 | What it does                                                                                                             | Platform        |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------ | --------------- |
| `theme-switch`         | Copies `themes/<name>` → `themes/current` and patches per-app settings (nvim, alacritty, herdr, btop, claude, codex, VS Code). `bin/theme-switch` or `theme <name>` | Cross-platform |
| `herdr-config`         | Patches `~/.config/herdr/config.toml` in place (`ensure-keys` copies the `[keys]` table from `configs/herdr/keys.toml`, `sync-theme`, `set`, …) — Herdr's server rewrites the file, so the whole file is never templated. `git-clean` is the clean filter for the stowed macOS copy | Cross-platform |
| `llamacpp-sync`        | Rebuilds pi's / opencode's `llamacpp*`, `vllm*` and `openrouter` provider model defs from live `/v1/models` endpoints, preserving per-model tuning. The `sync-models` action in `los` | Cross-platform |
| `llamacpp-audit`       | Read-only cross-check of `~/models` vs the INI presets vs the client configs; `--remote` also parses every GGUF and compares it to HF sizes | Cross-platform |
| `subslots`             | Answers "how many subagents can I start right now?" from the auto router's lease arbiter: total slots, leased, headroom, free, and who holds them (`pi:<pid>`, `work-agent`, `cron`…). A lease is held for as long as an agent lives, so unlike llama.cpp's `/slots` it counts agents, not requests in flight — an idle-between-calls agent still occupies its slot. `--watch` refreshes every 2 s, `--json` for scripts, `AUTOROUTER_URL` for another port. Read-only; needs `jq` | Local-LLM boxes |
| `listen`               | Streaming speech-to-text to stdout (faster-whisper in a venv; `mock` provider for tests)                                   | Linux (pulse) / macOS |
| `say`                  | Local text-to-speech via Kokoro TTS (`KOKORO_VOICE` knob), through the `kokoro-serve` socket. Speaks only while the model is ALREADY loaded and never loads it itself (exit 3 with `los-tts load` when it is not; `KOKORO_ALLOW_LOAD=1` opts in, and also enables the in-process fallback for boxes without the daemon) | Linux / macOS   |
| `kokoro-serve`         | Resident Kokoro daemon behind `$XDG_RUNTIME_DIR/kokoro-tts.sock` (`kokoro-tts.service`, installed by setup). ~1 GiB loaded; unload/reload from `los` (the `kokoro` row, `los-drain`, `los-tts`) without stopping it; `KOKORO_IDLE_SECONDS` for a sleep timer | Linux (systemd) |
| `converse`             | Push-to-talk voice loop: `listen` → opencode → `say` in one terminal                                                       | Linux / macOS   |
| `gpu-cap`              | Pin/release the iGPU shader clock (amdgpu DPM masking) via pkexec — global to the GPU, used to throttle llama.cpp         | Strix Halo only |
| `bt-controller-refresh`| Power-cycles the MT7925 Bluetooth controller on earbud disconnect (watch mode, systemd service; `--now` = alias `btfix`) | Linux (the Framework) |
| `llamacpp-fetch-missing` | Runs the per-OS model fetch recipe in plan mode (`LOS_FETCH_PLAN`), prints the missing/out-of-date GGUFs with sizes, asks `Download models now? [y/N]`, then fetches for real. `--ask` prints + asks and downloads nothing (exit 0 = go ahead, 10 = no): that is how a parallel update asks, in the pane you are watching rather than inside the unfocused `models` workspace, and `--select-out F` carries the first-install picks into that run. On a box with no model yet (first install) the ask is an fzf multi-select over every model the recipe knows, big ones included, and only the picks are fetched (`LOS_FETCH_SELECT`). `LOS_FETCH_YES=1` skips the prompt; no tty or no answer = nothing fetched. The `models` job of a parallel update | Local-LLM boxes |
| `dotfiles-job`         | One step of a parallel update (`sysupdate`, `llamacpp`, `models`, `profile`), run by `setup.sh` in its own Herdr workspace when the update starts inside Herdr; writes its exit code to the rc dir the main thread polls | Cross-platform |
| `phone`                | Uses an Android phone over USB adb as a webcam and/or second display (wlr-randr for the Hyprland gotchas)                  | Linux (Omarchy) |
| `hypr-workspace-layout-cycle` | Omarchy's `SUPER + L` workspace-layout cycle with one stop added: `dwindle → scrolling → floating → 3 columns`. Only the added stop is here (it applies `lua:custom-3-cols` through `o.workspace_mode` and writes Omarchy's mode file); every other press is handed to `omarchy-hyprland-workspace-layout-toggle`, and `SUPER + ALT + L` (back) is not rebound. Bound in `configs/hypr/.../bindings.lua`, layout in `custom-3-cols.lua` | Linux (Omarchy) |

Voice pipeline install (one-time, per script header). `~/dotfiles/setup.sh`
provisions the `say` runtime itself (venv, wheels, and the offline Kokoro model
cache) — the commands below are the manual equivalent when the setup cannot reach
a version manager for Python 3.11:

```sh
# listen
python3.11 -m venv ~/.local/share/listen-stt && ~/.local/share/listen-stt/bin/pip install faster-whisper numpy
# say
python3.11 -m venv ~/.local/share/kokoro-tts && ~/.local/share/kokoro-tts/bin/pip install 'torch==2.5.1+cpu' --index-url https://download.pytorch.org/whl/cpu && ~/.local/share/kokoro-tts/bin/pip install kokoro soundfile 'transformers<4.50'
```

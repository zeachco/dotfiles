# Architecture

The key concepts behind this repo: how it is organized, what each moving part does, and
where the load-bearing decisions live. Machine-specific deep dives:
[ryzen-llm-setup.md](ryzen-llm-setup.md) (Strix Halo local-LLM runbook).

One repo, many machines. `setup.sh` detects the OS and applies two tiers — a **shared base
profile** and an **OS-specific override**. Configs are symlinked with GNU Stow, shell state is
copied and sourced, packages go through a package-manager abstraction. Everything is
idempotent: re-running `setup.sh` (or `dotfiles_update`) **is** the update mechanism.

## Big picture

```
setup.sh
├─ herdr_fan_out                   (inside Herdr only: sysupdate | llamacpp | models | profile
│                                   run in parallel workspaces; model choice is fzf in the
│                                   visible pane, then selected files fetch in a workspace)
├─ OS detection                    (dotfiles_variant in utils.sh: one copy of the rules)
├─ clean_imports                   (strip old source hooks from the shell rc)
├─ install_profile "shared"        (base tools + configs on every OS)
├─ install_profile "<variant>"     (osx | nixos | archlinux | rpi3 | termux)
└─ variants/omarchy/setup.sh       (archlinux only, when `omarchy` is installed)
```

The Framework Desktop keyboard-LED ring has no step of its own here: it is an
addon of the los daemon (`llamacpp/los/addons/framework-rgb`, issue #5), built
and installed by `llamacpp/los/setup.sh` within the llama.cpp stack (the old
`framework-ryzen/setup.sh` root-daemon step was retired with it).

**Core files**: `setup.sh` (orchestrator) · `utils.sh` (`install_profile`, `stow_link`,
`install`, …) · `variants/*/setup.sh` (packages) · `variants/*/profile.sh` (shell state).

## OS detection

One function, `dotfiles_variant` (utils.sh), shared by `setup.sh`, `herdr_fan_out`
and `bin/dotfiles-job` — there is no second copy of the rules:

1. Termux override first: `$TERMUX_VERSION` / `PREFIX` containing `com.termux`
   → **termux**.
2. `uname` → `Darwin` → **osx**.
3. Linux, in order: `/etc/NixOS` or `ID=nixos` in `/etc/os-release` → **nixos**;
   `/etc/arch-release` or a `pacman` binary → **archlinux**; the Raspberry Pi 3
   device-tree model (`/proc/device-tree/model`) → **rpi3**. Any other
   distribution gets no variant and runs the shared profile alone.
4. Anything else (not Linux, not Darwin): no setup.

## Variants (`variants/*`)

| Variant     | PM           | Stow configs                       | Notes                                             |
| ----------- | ------------ | ---------------------------------- | ------------------------------------------------- |
| shared      | agnostic     | alacritty, tmux, pi, claude, codex | Base: git config, rg, fd, gh, fzf, tmux, pi, Claude Code + Codex (shared skills), herdr keymap (`configs/herdr/keys.toml`) |
| osx         | brew         | aerospace, sketchybar, herdr, …   | Generates herdr os.toml, `option_as_alt`, launches Herdr via `$SHELL -l -i -c` |
| archlinux   | pacman + yay | wireplumber, opencode              | AUR helpers, `pac*`/`yay*` functions, llama.cpp build sync |
| nixos       | nix profile  | wireplumber, alacritty-archlinux, opencode | Package parity with archlinux via `nix profile` (nixpkgs attribute names; `make`→`gnumake`, `vlc-cli`→`vlc`…), minus ryzen / llama.cpp utilities and Arch-only bits (`yay`, split `vlc-plugin-*`); root-level state (login shell, fonts, pipewire, avahi, flatpak) is the `dotfiles.nix` module linked into `/etc/nixos`; `nix*` functions |
| termux      | pkg          | none                               | Android; redefines `killport`/network helpers     |
| rpi3        | apt          | tmux, nvim, pi, opencode, herdr    | Raspberry Pi 3 (1 GB): the one variant that REPLACES the shared profile instead of layering on it; agents point at the LAN LLM box |
| omarchy     | pacman       | hypr, foot, alacritty-omarchy     | Setup-only overlay on archlinux (Hyprland bindings), no shell profile |

**Inheritance**: the shared profile is sourced **first**, then the OS profile, so OS-specific
functions can shadow shared ones (e.g. termux redefines `killport`).

## Stacks (`profile.toml`)

Optional features are opt-in per machine, not decided by OS, hardware or memory alone
(GitHub issue #2). `profile.toml` at the repo root records the answer; it is untracked
machine-local state, written by `bin/dotfiles-stack` and hand-editable:

```toml
kokoro = true            # Kokoro TTS behind `ai-say`/`converse` (~200 MB torch)
listen = false           # local speech-to-text behind `listen` (~200 MB faster-whisper)
llamacpp = true          # the llama.cpp router + subsystem
bigscreen = true         # Plasma Bigscreen (TV boxes)
phone = true             # phone-as-webcam / second-screen bootstrap
hue = true               # Philips Hue CLI + the Omarchy bar widget
llamacpp_cap = 90        # percent of the machine the llama.cpp router can use (10-100)
```

Only boolean `id = true|false` lines and the number `llamacpp_cap` are parsed (grep/sed/tr, bash 3.2 clean). **A missing
file or key means legacy behaviour: install what the box supports.** Only an explicit
`false` turns something off, so boxes that never answered the wizard keep working.

- **The question**: `setup.sh` calls `stack_ask_if_missing` right after the shared profile
  installs (fzf is available then), serial path and Herdr fan-out alike. No file, a
  terminal and fzf present = the fzf picker opens with a preview per optional stack.
  `esc` writes nothing (defaults stand, the ask comes back); enter with nothing selected
  writes everything off. No terminal or no fzf = silently skipped.
- **The answers** gate the installs: `stack_enabled <id>` (utils.sh) guards the llama.cpp
  subsystem in archlinux/osx variants, `vllm` and `tiles` on osx, `bigscreen`, `phone`
  and `hue` in the omarchy overlay, and the kokoro/listen runtimes in the shared profile.
  `hue` installs the openhue CLI binary and offers the bridge pairing; its bar widget
  (plugins/olivier.hue) shows as soon as openhue is installed (paired or not) and its
  card says how to pair when no bridge key exists yet. On local-LLM hardware, models are
  downloaded from los: type a few characters in the TUI's model filter to search
  HuggingFace, pick a preset the resources-aware advisor computed for this box, and the
  download writes it as the model's section in models.ini (specs/model-presets.md).
  `listen` is
  explicit-only: nothing installed it before the wizard, so only a written
  `listen = true` creates the venv.
- **The llama.cpp resource cap**: when `llamacpp` is selected, the wizard then asks for
  a percent (default 90, clamped to 10-100) and writes `llamacpp_cap`. The two router
  `install.sh` scripts read it through `llamacpp/shared/_cap.sh` and set llama-server
  limits: `--models-memory-margin` keeps (100 - cap)% of the GPU memory free, and
  `--threads`/`--threads-batch` use cap% of the usual thread count. llama-server has no
  limit for GPU compute: a generation that runs uses the full GPU. A missing key keeps
  the old values (Linux: 20 GiB margin, half the cores; macOS: no margin, automatic
  threads). `dotfiles-stack cap [percent]` shows or sets it. `LOS_CAP`,
  `LOS_MEMORY_MARGIN` and `LOS_THREADS` override it for one install run.
- **Re-asking**: `dotfiles_update --setup` (also implied when `profile.toml` is missing).
  Surgical CLI edits: `dotfiles-stack enable|disable <id>`, `dotfiles-stack cap`, and
  `dotfiles-stack status` to read the file back. fzf cannot
  pre-select existing picks (no such feature), so the re-pick header prints what is on
  and `enable/disable` exists for one-flag changes.

## Stow (`configs/` → `$HOME`)

Each entry in `configs/` is a Stow package that mirrors the home-directory structure:
`configs/nvim/.config/nvim/…` → `~/.config/nvim/…`. `stow_link <pkg>` (utils.sh) does:

1. Installs `stow` itself if missing.
2. Runs `ensure_current_theme` (see Themes) — the nvim colorscheme files are generated from the
   active theme before stow links them.
3. Simulates the stow and **deletes conflicting targets** (files, symlinks, or whole directories
   not owned by stow) so the real stow cannot fail.
4. `stow --target=$HOME <pkg>`, falling back to `--restow` on failure.

**Override pattern**: a base package holds shared config, per-OS packages add/override files —
e.g. `alacritty` (shared window padding) + `alacritty-osx` (Nerd Font family, `option_as_alt`).
The last stowed package wins per file.

**Shared agent skills** (`skills/`): one directory per skill (`<name>/SKILL.md`), used by
every harness. Each harness package carries a relative symlink to it
(`configs/claude/.claude/skills`, `configs/codex/.codex/skills`,
`configs/opencode/.config/opencode/skills`, `configs/pi/.pi/agent/skills`), and `unfold_dir`
(utils.sh) creates the harness's skills directory before the package is stowed, so Stow links
each skill on its own (`~/.claude/skills/<name>` → `…/skills/<name>`) rather than folding the
whole directory into the repo. The harness's own entries — Claude Code's `.trash/` and
`synced/`, Codex's `.system/`, omarchy's skill links, per-box installs like `use-railway` —
stay beside the links in `$HOME`. The same helper keeps `~/.claude`, `~/.codex` and
`~/.pi/agent` (sessions, credentials) from ever being folded into the repo.

**Machine-local state is gitignored, not stowed as tracked content**: `themes/current`,
`configs/alacritty/…/theme.toml`, pi's `models.json` (seeded from `models.seed.json`), pi's
`auth.json`, the auto-generated herdr-agent-state files, and the repo-root `profile.toml`
(per-machine stack opt-in, see Stacks above). Anything that differs per box
belongs there — a tracked copy would flip on every sync. Claude Code's `settings.json` is the
one that cannot be split: its `theme` and `hooks` keys are machine state inside a tracked file,
so a clean filter (`.gitattributes`, registered by `variants/shared/setup.sh`) strips them in
git — the same remedy as herdr's config.

pi's `settings.json` is tracked (it declares the packages pi loads) except for the same
one kind of key: `defaultProvider`/`defaultModel` are the startup `/model` pick, and it
differs per box — the rpi3 board and the phone default to the LLM box through the
`llamacpp-remote` provider while a workstation defaults to its own los daemon
(`llamacpp-auto`/`auto`). `pi_set_default_model <provider> <model>` (utils.sh) writes
the pair, each variant's setup calls it on every run, and `filter.pi-settings` strips the
two keys in git, so neither box shows a diff for the other's choice. A fresh clone has no
default until its variant setup runs.

**Which llama.cpp server the agents use is baked in: every box runs the los
daemon, and the clients point at it.** The shared profile
(`variants/shared/setup.sh`) builds `llamacpp/los` on every box (the rust
toolchain comes from the package manager with it), so each machine serves the
request path on :7080 — the `auto` alias, the tiers, the slot leases — and
federates with other los boxes (`remotes.json`, `los remote add <url>`): the
daemon merges every box's models into one pool and forwards a request for a
remote model to the box that serves it. The clients point at the local daemon
(the seed's `llamacpp` and `llamacpp-auto` providers); a box with no local
llama.cpp simply serves what its remotes serve. The old per-machine wizard
(`bin/pi-llm-source`, `~/.pi/agent/llm-source.conf`) is gone; a box that still
carries the conf gets migrated on the next setup run: its remote URL becomes a
los federation remote and the clients re-point at the local daemon. The
llama.cpp router build stays behind the hardware gate
(`llamacpp/shared/_hw-gate.sh`) — the expensive part is only on the
local-model boxes.

## Shell profiles

`install_profile <variant>` (utils.sh) does **not** link — it **copies**:

1. Runs `variants/<variant>/setup.sh`.
2. Copies `variants/<variant>/profile.sh` → `~/.dotfiles_<variant>`.
3. Appends a marked source hook to the shell rc (`~/.zshrc`, `~/.bashrc`, …):
   `[[ -f ~/.dotfiles_<variant> ]] && source ~/.dotfiles_<variant> # zeachco-dotfiles <variant>`

`clean_imports` strips every `# zeachco-dotfiles` line before re-appending, so repeated runs
never accumulate hooks (it also backs up the rc to `*.backup` first).

**Consequence**: `~/.dotfiles_*` are *copies made at install time*, not live links. A change to
a profile (e.g. a new port in `AI_LLAMA_URL`) reaches you only after re-running `setup.sh` /
`dotfiles_update` — an already-open shell keeps the old values.

`shared/profile.sh` is the workhorse: git aliases via `_set` (print the real command before
executing), `dotfiles_update`, `repos`, `killport`, devbox auto-entry (`ds` /
`check_for_devbox`), one-shot shell init (`DOTFILES_INIT_CMD`), and it sources the partials:

- `variants/shared/_ai_tools.sh` — `summarize`, `tab_autoname` (gemma-4-E2B on the router)
- `variants/shared/_devbox.sh` — `check_for_devbox`: devbox auto-entry, one copy for the
  shared profile and the termux `cd` hook
- `variants/shared/_git_aliases.sh` — `use`, `_set`, `gcommits` and the common git aliases
  (gba, gaa, gd, gs, …), one copy for the shared, termux and rpi3 profiles; variant-specific
  aliases (gpaa, pr, lt, termux-*, …) stay in their own profile
- `variants/shared/_worktrees.sh` — git-worktree + Herdr helpers
- `variants/shared/_streaming.sh` — media streaming helpers
- `variants/shared/_update_sync.sh` — `dotfiles_update_sync`: the fetch + local-work guard +
  reset half of `dotfiles_update`. The rpi3 and termux variants define their own
  `dotfiles_update` and source the same partial, so the guard is one copy for all three.

The llama.cpp control layer is not sourced shell at all: it is the `los` binary
(`llamacpp/los/`, Rust), installed by the per-OS setup on the two local-model boxes —
see [The llama.cpp subsystem](#the-llamacpp-subsystem-llamacpp).

## Package managers

`utils.sh` abstracts apt / pacman / brew / pkg (Termux) / `nix profile` (NixOS) behind a few
functions:

| Function          | Checks presence by                    | Use for                                                        |
| ----------------- | ------------------------------------- | -------------------------------------------------------------- |
| `install <cmd> [pkg]` | `command -v <cmd>`                 | Anything that ships a binary                                   |
| `install_pkg <pkg>`   | the PM's own database (`dpkg-query`, `pacman -Q`, `brew list`, `nix profile list`) | Headers, libraries, plugins — anything with no binary to probe for |
| `script_install <cmd> [args…]` | `command -v <cmd>`       | One-shot install commands (argv, never eval)                   |
| `needs` / `exists`    | `command -v`                          | Predicates used by the above                                   |

On NixOS the imperative layer is the user's `nix profile` (`nixpkgs#<pkg>`), gated by
`is_nixos` so a box that merely has nix installed keeps its native package manager. What
needs root is declarative instead: `variants/nixos/dotfiles.nix` is linked to
`/etc/nixos/dotfiles.nix` by the variant's setup and imported from `configuration.nix` by
hand, then applied with `nixup` (`nixos-rebuild switch`).

The split between `install` and `install_pkg` is load-bearing: `command -v vulkan-headers` can
never succeed, so `install` re-ran the package manager on every update until `install_pkg`
existed.

## Utilities (`bin/`)

Standalone helpers, invoked by absolute path from profiles, nvim, and the setup scripts (there
is no PATH entry). Full index with knobs and platform notes: [`bin/README.md`](../bin/README.md).
Mostly: theme switching, Herdr config patching, llama.cpp client sync/audit, and a voice
pipeline (`listen` → `converse` → `ai-say`).

## Themes (`themes/`)

Each theme is a directory of per-app files (alacritty, neovim, herdr, btop, claude, codex,
VS Code). `bin/theme-switch` copies the chosen theme to `themes/current` (gitignored — machine
state) and patches the per-app settings. `ensure_current_theme` (utils.sh) seeds the nvim
`theme-light`/`theme-dark` files from the active theme on every stow, so the nvim colorscheme
follows the theme without manual steps.

On macOS the theme follows the system appearance. The launchd agent `com.zeachco.theme-auto`
watches `~/Library/Preferences/.GlobalPreferences.plist` and runs `bin/theme-auto`. If macOS
changed to dark, the script calls `theme-switch dracula`. If macOS changed to light, it calls
`theme-switch catppuccin-latte`. The script saves the last mode in
`~/.local/state/dotfiles/theme-auto-mode` and does nothing when the mode is the same, so a
manual `theme <name>` stays active until macOS changes mode again.

## The llama.cpp subsystem (`llamacpp/`)

Local model serving for exactly two machines — an Apple Silicon Mac (Metal) and the Strix Halo
box (Vulkan) — gated by `llamacpp/shared/_hw-gate.sh` so no other host that runs
`dotfiles_update` brew-installs llama.cpp or burns cores on a rebuild. Not installed on NixOS:
the shared `clone.sh`, the per-OS `llamacpp/<variant>/setup.sh`, and the herdr `models` job all
no-op there (`is_nixos`).

- **`los/`** — the control layer, one Rust binary (spec:
  [specs/los.md](../specs/los.md)): `los daemon` (systemd --user / launchd agent) watches the
  router, keeps the resident snapshot + measured footprints, replays them when the router comes
  up empty, feeds herdr (tab label, sidebar tokens) and serves a control API on
  `$XDG_RUNTIME_DIR/los.sock`; `los` is the TUI; `los load/unload/drain/check/restart/tts/models/
  status` replace the old los-* shell verbs. Built by `llamacpp/los/setup.sh` on every
  `dotfiles_update` (incremental) on the two local-model boxes only.
- **`shared/`** — cross-OS: GGUF integrity verification (`verify-models.sh`),
  `clone.sh` (clones `~/dev/llama.cpp`), `_hw-gate.sh`, `_cap.sh`.
- **`osx/`** — brew install, the router and the auto router (`auto` alias, `:7080`) as launchd
  *user agents*, the root LaunchDaemon that
  raises Metal's wired-memory cap, `osx.ini` presets.
- **`archlinux/`** — the router as one systemd *user* unit on `:7070` (`--no-models-autoload`:
  every load is a `los` action; one `models.ini`, one `~/models/llama`), and
  `update.sh` (keeps the checkout + Vulkan build current on `dotfiles_update`, gated to the
  Strix Halo box). Models are downloaded from los's huggingface addon. The three-tier layout (light/cheap/heavy) was retired 2026-11-06; the
  los-snapshot timer + llama-router-restore unit retired 2026-12-17 (the los daemon does both).

The router, model lifecycle, and client integration: [`llamacpp/README.md`](../llamacpp/README.md).
The Strix Halo machine runbook (GTT unlock, backend choice, incidents, per-model numbers):
[ryzen-llm-setup.md](ryzen-llm-setup.md).

## The vLLM subsystem (`vllm/`)

vLLM runs beside llama.cpp on the Apple Silicon Mac only, through the vllm-metal plugin
(MLX). `vllm/osx/setup.sh` (called from `variants/osx/setup.sh`, opt-out
`DOTFILES_SKIP_VLLM=1`) brew-installs vllm-metal and installs the launchd user agent
`com.zeachco.vllm`. The agent is idle until `vllm-ctl use <id>`.

- **One model for each server process.** There is no router: `vllm-ctl use <id>` writes
  the active id (`~/.local/state/vllm/active`, machine state) and restarts the agent,
  which runs `vllm serve` for the matching line of `vllm/osx/models.conf` on
  `127.0.0.1:8000`.
- **Weights** are MLX repositories in the HuggingFace cache, not the GGUF files in
  `~/models`. The server runs with `HF_HUB_OFFLINE=1`; `vllm-ctl fetch <id>` is the only
  download path.
- **Clients**: the `vllm` provider in pi and opencode. `bin/llamacpp-sync` syncs `vllm*`
  providers from `/v1/models` (`max_model_len` is the context), and `vllm-ctl use` runs it.

Details: [`vllm/README.md`](../vllm/README.md).

## Per-OS service management

The same "long-running thing" is installed per-platform with the platform's native mechanism:

- **macOS (launchd)**: user agents in `~/Library/LaunchAgents` (Aqua session → they survive
  reboots and come back on GUI login). launchd performs **no variable expansion** — paths are
  baked in at install time. Root sysctl changes need a LaunchDaemon (`iogpu.wired_limit_mb`).
  GUI apps like Alacritty start from launchd with a bare PATH, so anything they spawn (Herdr)
  is launched through `$SHELL -l -i -c` to get the real environment.
- **Arch (systemd `--user`)**: `~/.config/systemd/user/*.service` with `WantedBy=default.target`
  so units return at login. Router units carry `CPUQuota`/`--threads` caps by default.
- **Framework Desktop RGB**: no daemon of its own. The keyboard-LED ring is
  an addon of the los daemon (`llamacpp/los/addons/framework-rgb`, issue #5);
  the privileged LED write goes through `los-rgb-helper`, a tiny root-owned
  helper installed with a sudoers NOPASSWD rule by `llamacpp/los/setup.sh`,
  which also retires the old `framework-rgb@<user>.service` root daemon when
  it finds it installed.

All installers follow the same contract: render the artifact, compare with what is installed
(`cmp -s`), and exit before touching the running service when nothing changed — so a no-op
`dotfiles_update` never prompts for a password or restarts a router.

## Testing / updating

```sh
bash ~/dotfiles/setup.sh   # full, idempotent
dotfiles_update            # git pull + setup (warns before destroying local work)
dotfiles_update --setup    # ... and re-run the stacks wizard before applying
                           #   (implied automatically when profile.toml is missing)
source ~/.zshrc            # reload shell state only
```

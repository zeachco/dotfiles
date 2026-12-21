# AI Agent Guide: Dotfiles Architecture

Cross-platform dotfiles using two-tier profiles (shared base + OS-specific overrides) and GNU
Stow for config symlinks.

**Start here, then read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)** — it documents the key
concepts: the setup flow, OS detection, variants, the Stow system, shell profile inheritance,
package-manager abstraction, utilities, themes, the llama.cpp subsystem, and per-OS service
management. This file keeps only the map and the gotchas.

## Repository map

| Path                | What lives there                                                    |
| ------------------- | ------------------------------------------------------------------- |
| `setup.sh`          | Orchestrator: OS detection → `install_profile shared` → `install_profile <variant>` → extras |
| `utils.sh`          | `install_profile`, `stow_link`, `install`/`install_pkg`, `clean_imports`, theme seeding |
| `variants/`         | One dir per OS (+ shared base): `setup.sh` (packages) + `profile.sh` (shell state), partials in `_*.sh`; `nixos/dotfiles.nix` is the declarative root-level half of that variant |
| `configs/`          | Stow packages, mirroring `$HOME`: `configs/nvim/.config/nvim/…` → `~/.config/nvim/…` |
| `skills/`           | Agent skills shared by every harness (Claude Code, Codex, opencode, pi), one dir per skill; each `configs/<harness>` package links it in |
| `llamacpp/`         | Local model serving: the los daemon/TUI in Rust (`los/`, spec [specs/los.md](specs/los.md)), hardware-feedback addons (`los/addons/`, incl. the Framework keyboard-LED ring), fetch lib, osx (launchd) + archlinux (systemd) — see [llamacpp/README.md](llamacpp/README.md) |
| `vllm/`             | vLLM serving beside llama.cpp, Apple Silicon Mac only (vllm-metal, launchd agent, one model at a time) — see [vllm/README.md](vllm/README.md) |
| `bin/`              | Helper scripts, invoked by absolute path — see [bin/README.md](bin/README.md) |
| `modem/`            | Dead-gateway workaround (`gwshare`): ARP takeover + NAT that shares the box's wifi with a LAN whose gateway has no WAN; runbook, systemd unit, tests in `tests/gwshare/` |
| `specs/`            | Design specs for the long-lived pieces (`los.md`)                     |
| `tests/`            | Test suites (one dir per tool), all run by `tests/gate.sh`            |
| `vendor/`           | Vendored third-party content (`mattpocock-skills` submodule)          |
| `themes/`           | Per-app themes; `themes/current` is machine state (gitignored)       |
| `docs/`             | [Architecture](docs/ARCHITECTURE.md) · [Strix Halo LLM runbook](docs/ryzen-llm-setup.md) · [Voice session](docs/voice-session.md) |
| `todos/`            | Scratch notes, not part of the system                                |

## Working rules

- **Work on the current branch.** Do not create a git worktree unless the user asks for one.
  This also applies to sub-agents: do not start them in a worktree.

## Gotchas (each one was paid for)

- **`~/.dotfiles_*` are copies, not links.** `install_profile` copies `profile.sh` at install
  time. A profile change reaches a machine only after re-running `setup.sh` /
  `dotfiles_update` — an already-open shell keeps the old values.
- **Inside Herdr, `setup.sh` fans out.** With `HERDR_ENV=1` and `herdr` on PATH, `setup.sh`
  only opens one Herdr workspace per long step (`sysupdate`, `llamacpp`, `models`, `profile`,
  via `bin/dotfiles-job`), waits for their rc files, closes the workspaces that passed and
  leaves a failed one open. The `models` job (local-LLM boxes only) is
  `bin/llamacpp-fetch-missing`, and its prompt is **not** in that job's workspace:
  `herdr_fan_out` asks `Download models now? [y/N]` in the main pane (`--ask`) and only opens
  the workspace for a yes, launched with `LOS_FETCH_YES=1` written into the `herdr pane run`
  command — a pane inherits the Herdr server's environment, so nothing exported by `setup.sh`
  reaches it, and a `[y/N]` sitting in an unfocused workspace was simply never seen before it
  timed out (5 min = no). No answer, a no, or a plan that needs nothing = no workspace at all
  and a clean update. On a box with no model at all (first install) the ask is an fzf
  multi-select of every model in the recipe instead, and only the picks are fetched — they
  travel from `--select-out` into the job's `LOS_FETCH_SELECT`, so `--ask` + picker without
  `--select-out` exits 2 rather than silently downloading the whole plan; esc = nothing,
  offered again next time. The offer only happens in setup mode: `DOTFILES_SETUP=1` (set by
  `dotfiles_update --setup` or `./setup.sh --setup`, also implied on the first run, when `profile.toml` is missing);
  an ordinary `./setup.sh` on a configured box never asks. `DOTFILES_SKIP_MODELS=1` drops
  the job. The profile job re-runs `setup.sh` with `DOTFILES_JOB` set plus
  `DOTFILES_SKIP_SYSUPDATE` / `DOTFILES_SKIP_LLAMACPP`, so a new long step must honour a
  skip flag of its own or it runs twice. `DOTFILES_PARALLEL=0` forces the serial path.
  pacman calls wait on `/var/lib/pacman/db.lck` (`pacman_wait_lock`) because the system
  update and the profile install now share the one pacman database.
- **Stow packages override per file.** Base (alacritty, tmux) + per-OS packages (alacritty-osx,
  alacritty-omarchy); the last stowed package wins. `stow_link` deletes conflicting targets
  first, so never rely on a stale untracked file in `configs/`.
- **Machine-local state is gitignored**: `themes/current`, `configs/alacritty/…/theme.toml`, pi
  `models.json` (seeded from `models.seed.json` **before** stow — without the seed pi comes up
  with no llamacpp providers at all, which sync cannot repair; the termux setup re-points its
  `llamacpp-remote` provider at the LAN box `10.0.0.215:7070` and opens pi on `qwen3.8`), pi
  `auth.json`, `~/.pi/agent/llm-source.conf` (local or remote llama.cpp, written by
  `bin/pi-llm-source`; see below), herdr-agent-state
  files. pi's `settings.json` is tracked *except* `defaultProvider`/`defaultModel` (the startup
  `/model` pick, per box): each variant's setup calls `pi_set_default_model` (utils.sh) and
  `filter.pi-settings` strips the pair in git — osx defaults to `llamacpp-remote` (oli-llms),
  archlinux to `llamacpp`.
- **The local/remote llama.cpp choice wins over the variant defaults.** `setup.sh` asks once
  (`bin/pi-llm-source ask-if-missing`, also in the main pane before Herdr fans out) and
  re-applies `~/.pi/agent/llm-source.conf` after every variant, so a `remote` pick replaces the
  local `llamacpp*` providers with that box's model list in both pi and opencode. The pi
  extension `llamacpp-discover.ts` reads the same file; in remote mode it registers only
  `llamacpp-remote`, so it never re-adds a local router that does not run here. Re-ask with
  `bin/pi-llm-source ask`; no file means the legacy per-variant behavior.
- **Harness skill dirs are real directories, linked one skill at a time.** `unfold_dir`
  (utils.sh) creates `~/.claude/skills`, `~/.codex/skills`, `~/.pi/agent/skills` and
  `~/.config/opencode/skills` before their package is stowed, so Stow links each entry of
  `skills/` on its own instead of folding the whole directory (or the whole `~/.claude`) into
  the repo. Claude Code's `.trash/`/`synced/`, Codex's `.system/`, omarchy's skill links and
  per-box installs like `use-railway` stay in `$HOME`. A new skill reaches a machine on the
  next `dotfiles_update`.
- **Claude Code's settings.json is stowed through a clean filter.** `theme` (bin/theme-switch)
  and `hooks` (herdr's SessionStart hook, absolute path) are machine state and never reach
  git — a hook added there by hand is not tracked either. On a box whose
  `~/.claude/settings.json` predates the package, the first `stow_link claude` replaces it;
  re-run herdr's Claude integration afterwards to get the hook back.
- **Herdr's server rewrites its own config.** `~/.config/herdr/config.toml` is Stow-linked on
  macOS, but the server patches it in place (onboarding state, channel) and `herdr update`
  regenerates it wholesale, so the live file is git-ignored and seeded by setup from
  `configs/herdr/config.seed.toml` (only when absent); `bin/herdr-config` patches keys
  through the symlink — never retemplate the file. The keymap has one source for every
  platform, `configs/herdr/keys.toml`: `herdr-config ensure-keys` copies its `[keys]` table
  into the live config (re-run it after `herdr update`, which drops the table and leaves the
  prefix on ctrl+b). Hand-maintained changes go in the seed. Alt chords need `option_as_alt`
  (alacritty-osx) and CSI-u Enter bindings (alacritty, foot). Validate with `herdr config check`.
- **Termux runs a cross-compiled herdr.** Android refuses to execute the official static
  non-PIE release binaries (exec fails with "unexpected e_type"), and the official installer
  rejects Android. Building on the phone is not an option either: the vendored libghostty-vt
  needs Zig 0.16.0, Zig's aarch64-linux build is non-PIE too, and zig spawns LLD as a child
  process, which the kernel blocks under qemu-user. `bin/herdr-termux` installs the
  aarch64-linux-android build the zeachco/herdr-termux fork publishes instead (the termux port
  on top of upstream master, cross-compiled in CI), checking the sha256 and the PIE/bionic
  linkage. The termux variant seeds `~/.config/herdr/config.toml` directly (there is no Stow
  link for configs/herdr on the phone) and then applies `herdr-config`.
- **Termux runs a community-built opencode.** opencode's official npm package ships only
  darwin, linux (glibc and musl) and windows binaries. The musl linux-arm64 build is a static
  non-PIE ELF, which Android refuses to exec from app storage, and the glibc build needs a
  loader Termux does not have. `bin/opencode-termux` installs the native Android build the
  murafdev/opencode-termux port publishes in CI (OpenCode 2 as a single bionic PIE binary),
  checking the archive and the binary against the release SHA256SUMS and re-checking the
  PIE/bionic linkage. The termux variant keeps `~/.config/opencode` a real directory, then
  Stows the package, so the seeded `opencode.json` links into place and opencode's own state
  files stay out of the repo.
- **The Herdr server inherits a launchd environment on macOS** (Alacritty is started by launchd:
  `PATH=/usr/bin:/bin:/usr/sbin:/sbin`), so plugin commands and `[[keys.command]]` entries can
  only spawn things in those four directories unless the server was started with a real
  environment. `variants/osx/setup.sh` therefore launches Herdr through `$SHELL -l -i -c`
  (`-i` is load-bearing — zsh reads `~/.zshrc` only when interactive, and that is where the PATH
  exports live). A PATH change reaches the server only when **Alacritty** is relaunched; stopping
  the server alone respawns it from the client's stale environment. The only diagnostic is
  `herdr plugin log` (`No such file or directory (os error 2)`).
- **Alacritty live-reload races Stow.** `nudge_alacritty_reload()` (utils.sh) touches the
  alacritty tomls at the end of a variant setup, after the last write — the full rationale is in
  its comment.
- **`vllm serve <repo>` downloads a missing model without a question.** The vLLM agent
  therefore sets `HF_HUB_OFFLINE=1` and `vllm-ctl serve` refuses a model that is not on
  disk; `vllm-ctl fetch <id>` is the only download path, and no setup step calls it.
  vLLM holds one model for each process, so `vllm-ctl use <id>` restarts the server.
- **bash 3.2 on macOS.** Everything under `llamacpp/` that ships to the Mac (fetch lib, hw gate,
  verify) must not use associative arrays, `${var,,}`, mapfile, globstar, or GNU sed/awk.
- **Neovim `.git`/`.github` visibility** is handled by
  `configs/nvim/.config/nvim/lua/plugins/git-visibility.lua` (Telescope `hidden=true` + Neo-tree
  `always_show`). Edit that file, not the docs.

## Testing

`bash ~/dotfiles/setup.sh` (full, idempotent) · `dotfiles_update` (pull + reapply) ·
`source ~/.zshrc` (reload shell state).

## Agent skills

### Issue tracker

Issues live in GitHub Issues on `zeachco/dotfiles`; use the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five canonical labels, unchanged (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

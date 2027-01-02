#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

# git is assumed everywhere below, but a fresh install (NixOS in particular, where
# the system module that ships git only applies after nixos-rebuild switch) may
# not have it yet.
install git

# A ZIP bootstrap (README) leaves no .git, which dotfiles_update needs. The
# archive is a snapshot of main, so adopting origin/main loses nothing. HTTPS:
# a fresh machine has no SSH key yet; switch the remote later if you push.
if [[ ! -d "$DOT_DIR/.git" ]]; then
  echo -e "${WARN}converting ${NORM}$DOT_DIR into a git clone..."
  git -C "$DOT_DIR" init -q -b main
  git -C "$DOT_DIR" remote add origin https://github.com/zeachco/dotfiles.git
  git -C "$DOT_DIR" fetch -q origin main
  git -C "$DOT_DIR" reset -q --hard origin/main
fi

# git identity + the alias set; one copy lives in utils.sh (install_git_config)
# so the minimal variants (rpi3) get the same config without this whole script.
install_git_config

install fastfetch
install_pkg ripgrep # binary is rg; install_pkg queries the PM, so the
# already-installed case is a silent skip instead of a re-run of apt/pacman
install fd                    # fast find
# GitHub CLI. The package is `github-cli` on Arch -- there is no `gh` package
# there, so `pacman -S gh` fails on a fresh box. apt, brew, Termux and NixOS all
# call it `gh`. `install` keys off the binary name (gh) for the "already there?"
# check, same two-arg shape as the glab block below.
if command -v pacman &>/dev/null; then
  install gh github-cli
else
  install gh
fi
# Termux packages the GitLab CLI as glab-cli; the binary it ships is still
# `glab`, so `needs glab` skips it once the package is installed.
if [[ -n "${TERMUX_VERSION:-}" ]]; then
  install glab glab-cli
else
  install glab                  # gitlab-cli
fi
install jq                    # json parser
install eza                   # list tree for ls
install lazygit
install fzf
install tmux
# nvtop has no Termux package; the desktop variants keep it.
[[ -n "${TERMUX_VERSION:-}" ]] || install nvtop  # GPU process monitor
# ngrep has no Termux package; the desktop variants keep it.
[[ -n "${TERMUX_VERSION:-}" ]] || install ngrep

# Bash has built-in vi editing through Readline, so zsh-vi-mode is only
# relevant when Zsh is the user's login shell.
# Termux has no zsh-vi-mode package, so the phone skips it too.
if [[ ${SHELL##*/} == "zsh" && -z "${TERMUX_VERSION:-}" ]]; then
  if [[ ! -f "$(brew --prefix 2>/dev/null)/opt/zsh-vi-mode/share/zsh-vi-mode/zsh-vi-mode.plugin.zsh" ]] && \
     [[ ! -f "/usr/share/zsh-vi-mode/zsh-vi-mode.plugin.zsh" ]] && \
     [[ ! -f ~/.zsh-vi-mode/zsh-vi-mode.plugin.zsh ]] && \
     [[ ! -f ~/.nix-profile/share/zsh-vi-mode/zsh-vi-mode.plugin.zsh ]]; then
    install zsh-vi-mode
  else
    print_exists zsh-vi-mode
  fi
fi
# Claude Code and opencode come from mise when needed (omarchy picks them up
# on first `claude` invocation); no curl installer here.

# Local text-to-speech behind `ai-say`/`converse`. The runtime lives outside the repo
# (~/.local/share) and pulls ~200 MB of CPU-only torch wheels, so it is installed
# once and skipped on every later dotfiles_update. Python 3.11 specifically: torch
# 2.5.1+cpu stops at cp312 and Arch ships only the current Python, hence mise/uv.
# Omarchy ships mise; every other OS gets it from its package manager here.
install mise
# The rust toolchain: los (llamacpp/los) is a Rust daemon and every box builds it
# below, so cargo is a setup dependency here, not a dev afterthought. Arch,
# Homebrew and Termux ship it as `rust`; apt and NixOS as `cargo`.
if command -v pacman &>/dev/null || command -v brew &>/dev/null || [[ -n "${TERMUX_VERSION:-}" ]]; then
  install cargo rust
else
  install cargo
fi
KOKORO_VENV="$HOME/.local/share/kokoro-tts"
# Kokoro is a profile.toml stack (see bin/dotfiles-stack). A box that never answered
# the wizard and has no venv yet waits for the answer -- the torch wheels are ~200 MB
# and issue #2 wants a question there, not a default. A box that already has the venv
# keeps being maintained until it answers.
kokoro_wanted() {
  stack_enabled kokoro || return 1
  [ -d "$KOKORO_VENV" ] || [ -f "$PROFILE_TOML" ]
}
if kokoro_wanted && install_python_venv kokoro-tts 3.11; then
  kokoro_fresh=0
  if "$KOKORO_VENV/bin/python" -c 'import kokoro, soundfile' >/dev/null 2>&1; then
    print_exists "kokoro-tts"
  else
    echo -e "${WARN}installing ${NORM}kokoro-tts (torch, kokoro, soundfile)..."
    "$KOKORO_VENV/bin/pip" install 'torch==2.5.1+cpu' --index-url https://download.pytorch.org/whl/cpu
    # kokoro leaves transformers unpinned; 5.x calls torch.accelerator (torch>=2.6)
    # and breaks against the pinned torch 2.5.1+cpu, so stay on the 4.x line.
    "$KOKORO_VENV/bin/pip" install kokoro soundfile 'transformers<4.50'
    kokoro_fresh=1
  fi

  # `bin/ai-say` exports HF_HUB_OFFLINE=1, so the Kokoro model, the af_heart voice
  # and spaCy's en_core_web_sm must already be cached or the first run fails
  # offline. Warm after a fresh install or a cleared HF cache; cached is ~8 s.
  if { [ "$kokoro_fresh" = 1 ] || [ ! -d "$HOME/.cache/huggingface/hub/models--hexgrad--Kokoro-82M" ]; } &&
     "$KOKORO_VENV/bin/python" -c 'import kokoro' >/dev/null 2>&1; then
    echo -e "${WARN}downloading ${NORM}Kokoro-82M model and voice..."
    "$KOKORO_VENV/bin/python" -c '
from kokoro import KPipeline
pipeline = KPipeline(lang_code="a", repo_id="hexgrad/Kokoro-82M")
for _ in pipeline("ok", voice="af_heart"):
    pass
'
  fi
fi

# Resident Kokoro daemon (bin/kokoro-serve), so `ai-say` costs the speech and not the model
# load. systemd --user only: macOS keeps the in-process path (`ai-say` falls back on its own
# when the socket is absent). Same cmp-then-install shape as llamacpp/archlinux/install.sh,
# so re-running is a no-op; an edited unit is installed but not restarted mid-speech.
if kokoro_wanted && [[ "$(uname -s)" != Darwin ]] && command -v systemctl >/dev/null 2>&1 && [[ -x "$KOKORO_VENV/bin/python" ]]; then
  kokoro_unit="kokoro-tts.service"
  kokoro_tpl="$DOT_DIR/bin/$kokoro_unit"
  kokoro_dst="$HOME/.config/systemd/user/$kokoro_unit"
  mkdir -p "$HOME/.config/systemd/user"
  if [[ -f "$kokoro_dst" ]] && cmp -s "$kokoro_tpl" "$kokoro_dst" && systemctl --user is-active --quiet "$kokoro_unit"; then
    print_exists "$kokoro_unit"
  else
    command install -m 644 "$kokoro_tpl" "$kokoro_dst"
    systemctl --user daemon-reload
    echo -e "${WARN}installed ${NORM}$kokoro_unit (unload/reload the model from los)"
  fi
  systemctl --user enable --now "$kokoro_unit" >/dev/null 2>&1 ||
    echo -e "${FAIL}$kokoro_unit failed to start: journalctl --user -u $kokoro_unit${NORM}"
fi

# listen: local speech-to-text behind bin/listen (see that script for the runtime it
# expects). Nothing installed it before profile.toml existed, so enabling must be
# explicit: only a box that wrote the answer gets the ~200 MB faster-whisper venv.
if [ -f "$PROFILE_TOML" ] && stack_enabled listen && install_python_venv listen-stt 3.11; then
  LISTEN_VENV="$HOME/.local/share/listen-stt"
  if "$LISTEN_VENV/bin/python" -c 'import faster_whisper' >/dev/null 2>&1; then
    print_exists "listen-stt"
  else
    echo -e "${WARN}installing ${NORM}listen-stt (faster-whisper, numpy)..."
    "$LISTEN_VENV/bin/pip" install faster-whisper numpy
  fi
fi

stow_link alacritty
stow_link tmux

# pi (coding agent) — cross-platform config. Stow the config, then ensure the
# packages declared in its settings.json (configs/pi/.pi/agent/settings.json) are
# downloaded, since pi does not fetch user-level packages from that list on its own.
#
# models.json and models-store.json are git-ignored machine state: each box serves
# different models, and `llamacpp-sync` drops whatever the router does not serve.
# Seed them from the tracked templates BEFORE stow (see seed_file in utils.sh), or
# pi comes up with no llamacpp providers at all -- which sync cannot repair, since
# it fills in models but never creates a provider. The store seed keeps the model
# catalog available before pi rebuilds its cache.
seed_file "$DOT_DIR/configs/pi/.pi/agent/models.seed.json" \
  "$DOT_DIR/configs/pi/.pi/agent/models.json" \
  "pi models.json (run 'llamacpp-sync' to fill it in)"
seed_file "$DOT_DIR/configs/pi/.pi/agent/models-store.seed.json" \
  "$DOT_DIR/configs/pi/.pi/agent/models-store.json" \
  "pi models-store.json"
unfold_dir "$HOME/.pi/agent/skills"
stow_link pi
"$DOT_DIR/configs/pi/setup.sh"

# Claude Code and Codex. Both packages carry the shared agent skills (skills/,
# linked one skill at a time into the harness's own skills directory -- see
# unfold_dir), and Claude's one carries settings.json. Everything else under
# ~/.claude and ~/.codex is state the harness rewrites itself (sessions,
# credentials, project trust, Codex's config.toml), so it stays untracked.
unfold_dir "$HOME/.claude/skills"
stow_link claude
unfold_dir "$HOME/.codex/skills"
stow_link codex

# Herdr's config is Stow-linked on macOS (configs/herdr) but not on other
# platforms, and its server writes to the file either way (onboarding state,
# channel; `herdr update` regenerates it wholesale), so the live file is
# machine state and git-ignored. Seed it from configs/herdr/config.seed.toml
# only when absent, then patch the keymap and theme in place: the keymap has
# one source for every platform, configs/herdr/keys.toml, and ensure-keys
# copies its [keys] table into the live config.
seed_file "$DOT_DIR/configs/herdr/config.seed.toml" \
  "$DOT_DIR/configs/herdr/.config/herdr/config.toml" \
  "herdr config.toml"
# Older setups registered a clean filter for that file; drop it.
git -C "$DOT_DIR" config --remove-section filter.herdr-config 2>/dev/null || true
git -C "$DOT_DIR" config --remove-section filter.herdr-theme 2>/dev/null || true

# opencode.json is git-ignored for the same reason: llamacpp-sync rewrites its llamacpp*
# and openrouter model lists. Seed the hand-maintained parts with empty model lists;
# the sync fills the models in afterwards.
seed_file "$DOT_DIR/configs/opencode/.config/opencode/opencode.seed.json" \
  "$DOT_DIR/configs/opencode/.config/opencode/opencode.json" \
  "opencode.json (run 'llamacpp-sync' to fill in the models)"

# ---- the los daemon, on every box ----------------------------------------------------
# los serves the request path on :7080 (the `auto` alias, the tiers, the slot
# leases) and federates with other los boxes (remotes.json, `los remote add`):
# the clients on this box point at the daemon here, and the daemon forwards a
# request for a remote model to the box that serves it. So every box builds it,
# not only the local-model ones -- the hardware gate stays on the llama.cpp
# router build (llamacpp/<variant>/setup.sh), which is the expensive part.
# Termux keeps its own build (llamacpp/termux/setup.sh): no systemd there.
if [[ -z "${TERMUX_VERSION:-}" ]]; then
  bash "$DOT_DIR/llamacpp/los/setup.sh" ||
    echo -e "${FAIL}los daemon install failed${NORM}"

  # ---- one-time migration of the old pi-llm-source answer ---------------------------
  # The local/remote/both wizard (bin/pi-llm-source) is gone: los owns the
  # alternate servers now. A box that still carries ~/.pi/agent/llm-source.conf
  # gets migrated here: its remote URL becomes a los federation remote, the
  # clients re-point at the local daemon, and the conf is removed. All-or-
  # nothing: a box whose :7080 does not answer keeps the conf and retries on the
  # next run, rather than re-pointing clients at a daemon that is not there.
  migrate_llm_source() {
    local conf="$HOME/.pi/agent/llm-source.conf"
    [[ -f "$conf" ]] || return 0
    if ! curl -fsS --max-time 5 http://127.0.0.1:7080/v1/models >/dev/null 2>&1; then
      echo -e "${WARN}llm${NORM} the local los daemon is not answering on :7080; keeping llm-source.conf to migrate on a later run${NORM}"
      return 0
    fi
    local mode url
    mode="$(sed -n 's/^mode=//p' "$conf" | head -n1)"
    url="$(sed -n 's/^url=//p' "$conf" | head -n1)"

    # remote/both: the old answer becomes a federation remote of the local daemon.
    if [[ "$mode" == remote || "$mode" == both ]] && [[ -n "$url" ]]; then
      local los="$HOME/.local/bin/los"
      if [[ -x "$los" ]]; then
        "$los" remote add "$url" ||
          echo -e "${WARN}llm${NORM} los remote add $url failed; add it by hand: los remote add $url${NORM}"
      else
        echo -e "${WARN}llm${NORM} los is not installed; add the old remote by hand: los remote add $url${NORM}"
      fi
    fi

    # pi: the local providers come back from the seed (existing tuning kept,
    # baseUrl re-pointed), llamacpp-remote goes, and a startup pick on the
    # removed provider falls back to the auto alias.
    local pi_models="$HOME/.pi/agent/models.json"
    local pi_seed="$DOT_DIR/configs/pi/.pi/agent/models.seed.json"
    local pi_settings="$HOME/.pi/agent/settings.json"
    local tmp
    if [[ -f "$pi_models" && -f "$pi_seed" ]] && jq empty "$pi_models" 2>/dev/null; then
      tmp="$(mktemp)"
      if jq --slurpfile seed "$pi_seed" '
        (.providers // {}) as $p
        | .providers = (
            ($p + {
              llamacpp: (($p.llamacpp // $seed[0].providers.llamacpp) | .baseUrl = "http://127.0.0.1:7080/v1"),
              "llamacpp-auto": (($p["llamacpp-auto"] // $seed[0].providers["llamacpp-auto"]) | .baseUrl = "http://127.0.0.1:7080/v1")
            }) | del(."llamacpp-remote")
          )
      ' "$pi_models" >"$tmp"; then
        cat "$tmp" >"$pi_models"
        echo -e "${INFO}llm${NORM} pi: llamacpp providers -> the local los daemon"
      fi
      rm -f "$tmp"
    fi
    if [[ -f "$pi_settings" ]] && jq empty "$pi_settings" 2>/dev/null &&
      [[ "$(jq -r '.defaultProvider // ""' "$pi_settings")" == llamacpp-remote ]]; then
      tmp="$(mktemp)"
      if jq '.defaultProvider = "llamacpp-auto" | .defaultModel = "auto"' "$pi_settings" >"$tmp"; then
        cat "$tmp" >"$pi_settings"
        echo -e "${INFO}llm${NORM} pi: default model -> llamacpp-auto/auto"
      fi
      rm -f "$tmp"
    fi

    # opencode: provider.llamacpp re-points at the local daemon, so the model
    # refs (llamacpp/<id>) stay valid; a llamacpp-remote provider goes. The
    # live file is JSONC and hand-maintained: when it does not parse, leave it
    # and say what to edit by hand.
    local oc="$HOME/.config/opencode/opencode.json"
    if [[ -f "$oc" ]] && jq empty "$oc" 2>/dev/null; then
      tmp="$(mktemp)"
      if jq '
        if (.provider.llamacpp.options.baseURL? // null) != null then
          .provider.llamacpp.options.baseURL = "http://127.0.0.1:7080/v1"
        else . end |
        .provider |= del(."llamacpp-remote")
      ' "$oc" >"$tmp"; then
        cat "$tmp" >"$oc"
        echo -e "${INFO}llm${NORM} opencode: llamacpp -> the local los daemon"
      fi
      rm -f "$tmp"
    else
      echo -e "${WARN}llm${NORM} opencode.json does not parse; set provider.llamacpp.options.baseURL to http://127.0.0.1:7080/v1 by hand${NORM}"
    fi

    rm -f "$conf"
    echo -e "${INFO}llm${NORM} migrated the old pi-llm-source answer; llm-source.conf is gone"
  }
  migrate_llm_source
fi

# Claude Code reads a single settings.json too, and three of its keys are machine
# state: "theme" (bin/theme-switch flips it with the terminal theme), "hooks"
# (the herdr integration registers its SessionStart hook there with an absolute
# path -- for pi and opencode it drops a gitignored file instead) and "model"
# (the default /model picks, which differ per box). Same remedy: a clean filter
# strips them in git, the working copy keeps them.
git -C "$DOT_DIR" config filter.claude-settings.clean "jq 'del(.theme, .hooks, .model)'"

# pi's settings.json has the same problem with its startup model: "defaultProvider" and
# "defaultModel" are the /model pick saved by Ctrl+S, and it differs per box (the Mac's
# router does not serve the model the Mac should open on, so a Mac defaults to the Strix
# Halo box through the llamacpp-remote provider). Stripped in git for the same reason;
# each variant states its own pick with pi_set_default_model (utils.sh).
git -C "$DOT_DIR" config filter.pi-settings.clean "jq 'del(.defaultProvider, .defaultModel)'"

if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" ensure-keys
  "$DOT_DIR/bin/herdr-config" sync-theme
  "$DOT_DIR/bin/herdr-config" ensure-los-status
fi

# not using oh-my-zsh here (variants/osx/setup.sh still installs it)

# backup .zshrc
# Match the shell name, not a fixed path: NixOS ships zsh outside /bin and /usr/bin.
if [ "${SHELL##*/}" = "zsh" ]; then
  cp ~/.zshrc ~/.zshrc.backup
  # replace theme; the temp file lives next to ~/.zshrc so the mv is atomic
  # (a CWD-relative temp would land wherever setup was started from)
  tmp_zshrc="$(mktemp ~/.zshrc.XXXXXX)"
  awk '/ZSH_THEME=/ {sub(/=.*/, "=\"amuse\"")} 1' ~/.zshrc >"$tmp_zshrc" && mv -f "$tmp_zshrc" ~/.zshrc
elif [ -f ~/.bashrc ]; then
  cp ~/.bashrc ~/.bashrc.backup
fi

# projets's dev folder
{
  mkdir ~/dev >/dev/null 2>&1 && echo -e "${WARN}create ${NORM}~/dev folder"
} || {
  echo -e "${PASS}found ${NORM}~/dev folder"
}

# llama.cpp utilities are not installed on NixOS.
if ! is_nixos; then
  bash "$DOT_DIR/llamacpp/shared/clone.sh" ||
    echo -e "${FAIL}llama.cpp clone failed${NORM}"
fi

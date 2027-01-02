#!/usr/bin/env bash
# Minimal variant for the Raspberry Pi 3 (Debian, 1 GB RAM, aarch64).
#
# The board is a terminal, not a workstation. This variant REPLACES the shared
# profile instead of layering on top of it (setup.sh skipped `install_profile
# shared` when it detected the board): the full shared stack -- kokoro TTS, the
# llama.cpp clone, the desktop stows, the Framework daemon -- is too heavy for a
# 1 GB card. What the board actually uses lives here, in the same shape as the
# termux variant: a small package set, the git config, the editor/terminal
# configs, and the agent configs (pi, opencode, herdr) pointed at the LLM box on
# the LAN. The board never serves llama.cpp itself; it reaches the LLM box.
source "$HOME/dotfiles/utils.sh"

echo "Setting up Raspberry Pi 3 environment..."

sudo apt-get update -y

# Base tools. git first: the setup.sh submodule step and everything after it
# assume git, and the Pi image does not ship it.
install git
install curl
install wget
install jq # the pi package installer and the provider re-point below need it
install tree
install htop
install_pkg ripgrep # binary is rg; the Debian package is named ripgrep
install fzf
# `install nvim neovim`, not `install neovim`: the Debian package ships only
# /usr/bin/nvim, so a `command -v neovim` check never succeeds and apt would
# re-run on every dotfiles_update.
install nvim neovim
install tmux

# Power-user dev tools for SSH debug sessions: lazygit for the git TUI, gh for
# pull requests, fd and eza for fast find and tree views. Same set the shared
# profile installs, minus the desktop-only pieces (alacritty, glab, ngrep).
install lazygit
install gh
install_pkg fd-find # the Debian package is fd-find, the binary fdfind; the
# profile aliases `fd` to it
install eza

# git identity + the alias set (git b, git aa, git gs, ...) -- the same function
# the shared setup calls, so both paths stay in sync.
install_git_config

# pi (coding agent) config, same shape as the shared setup: seed the machine-local
# model files, link the skills one at a time, stow the package. The seed's
# llamacpp-remote provider already points at the LLM box (ai.local:7080),
# which the board reaches over mDNS -- verified with GET /v1/models from the Pi.
#
# The pi binary itself is NOT installed here (no variant installs it): the board
# needs Node.js 22.19+, which is out of band. Install it, then re-run setup to
# link the packages settings.json declares.
seed_file "$DOT_DIR/configs/pi/.pi/agent/models.seed.json" \
  "$DOT_DIR/configs/pi/.pi/agent/models.json" \
  "pi models.json (run 'llamacpp-sync' to fill it in)"
seed_file "$DOT_DIR/configs/pi/.pi/agent/models-store.seed.json" \
  "$DOT_DIR/configs/pi/.pi/agent/models-store.json" \
  "pi models-store.json"
unfold_dir "$HOME/.pi/agent/skills"
stow_link pi
# defaultProvider/defaultModel are machine state, stripped in git (same filter
# the shared setup registers).
git -C "$DOT_DIR" config filter.pi-settings.clean "jq 'del(.defaultProvider, .defaultModel)'"
"$DOT_DIR/configs/pi/setup.sh"

stow_link tmux
# The LazyVim/NVChad config from configs/nvim (the same stow the archlinux, osx
# and omarchy setups use). lazy.nvim bootstraps the plugins on first launch.
#
# LazyVim requires nvim >= 0.11.2 and Debian 13 ships only 0.10.4, so when the
# system binary is too old, install the pinned official arm64 tarball into
# ~/.local/nvim and link it into ~/.local/bin (Debian's ~/.profile puts that on
# PATH). The system package stays as the fallback. Bump NVIM_PIN_VER and
# re-run setup.sh to update; delete ~/.local/nvim to go back to the system one.
NVIM_MIN_VER=0.11.2
NVIM_PIN_VER=0.13.0
nvim_cur="$(command -v nvim &>/dev/null && nvim --version 2>/dev/null | head -n1 | awk '{print $2}' | sed 's/^v//')"
# Install when the resolved nvim is older than the minimum (head -1 of the two
# versions is the minimum itself only when it is the older-or-equal one).
if [[ "$(printf '%s\n%s\n' "$nvim_cur" "$NVIM_MIN_VER" | sort -V | head -n1)" != "$NVIM_MIN_VER" || -z "$nvim_cur" ]]; then
  if [[ ! -x "$HOME/.local/nvim-linux-arm64/bin/nvim" ]]; then
    echo -e "${WARN}installing ${NORM}nvim $NVIM_PIN_VER to ~/.local/nvim (system ships ${nvim_cur:-none})..."
    curl -fsSL "https://github.com/neovim/neovim/releases/download/v$NVIM_PIN_VER/nvim-linux-arm64.tar.gz" |
      tar -xz -C "$HOME/.local" || echo -e "${FAIL}nvim tarball download failed${NORM}"
  fi
  mkdir -p "$HOME/.local/bin"
  ln -sf "$HOME/.local/nvim-linux-arm64/bin/nvim" "$HOME/.local/bin/nvim"
fi
stow_link nvim

# opencode: same seed-then-stow shape as pi. The seed's llamacpp provider points
# at the local los daemon (every other box runs one); the board does not, so it
# re-points straight at the LLM box below.
seed_file "$DOT_DIR/configs/opencode/.config/opencode/opencode.seed.json" \
  "$DOT_DIR/configs/opencode/.config/opencode/opencode.json" \
  "opencode.json (run 'llamacpp-sync' to fill in the models)"
# The board has no los daemon: opencode's llamacpp provider points straight at the
# LLM box. The repo path, like the termux variant: stow_link below links it into
# ~/.config/opencode. Idempotent; a file that does not parse is left alone.
oc="$DOT_DIR/configs/opencode/.config/opencode/opencode.json"
if [[ -f "$oc" ]]; then
  if jq empty "$oc" 2>/dev/null; then
    tmp="$(mktemp)"
    if jq '.provider.llamacpp.options.baseURL = "http://ai.local:7080/v1"' "$oc" >"$tmp"; then
      cat "$tmp" >"$oc"
    fi
    rm -f "$tmp"
  else
    echo -e "${WARN}rpi3: opencode.json does not parse; set provider.llamacpp.options.baseURL to http://ai.local:7080/v1 by hand${NORM}"
  fi
fi
stow_link opencode

# herdr: the live config.toml is machine state (the server rewrites it, `herdr
# update` regenerates it), git-ignored and seeded from the tracked seed only
# when absent -- same as the shared setup.
seed_file "$DOT_DIR/configs/herdr/config.seed.toml" \
  "$DOT_DIR/configs/herdr/.config/herdr/config.toml" \
  "herdr config.toml"
# Older setups registered a clean filter for that file; drop it.
git -C "$DOT_DIR" config --remove-section filter.herdr-config 2>/dev/null || true
git -C "$DOT_DIR" config --remove-section filter.herdr-theme 2>/dev/null || true
stow_link herdr
# The keymap has one source for every platform (configs/herdr/keys.toml);
# ensure-keys copies its [keys] table into the live config.
if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" ensure-keys
  "$DOT_DIR/bin/herdr-config" sync-theme
  "$DOT_DIR/bin/herdr-config" ensure-los-status
fi

# The board has no local router and no los daemon: pi opens on the LLM box's
# qwen3.8 through the llamacpp-remote provider (the seed's model list; a live
# fetch picks auto).
pi_set_default_model llamacpp-remote qwen3.8

echo "Raspberry Pi 3 setup complete!"
echo "To run the pi agent on the board: install Node.js 22.19+, then"
echo "  npm install -g --ignore-scripts @earendil-works/pi-coding-agent"
echo "and re-run setup.sh so its packages get linked."
echo "The herdr and opencode binaries are not installed here either; the"
echo "configs are linked, and the harnesses work once their binaries exist."
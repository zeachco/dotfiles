#!/usr/bin/env bash
# Minimal variant for the Raspberry Pi 3 (Debian, 1 GB RAM, aarch64).
#
# The board is a terminal, not a workstation. This variant REPLACES the shared
# profile instead of layering on top of it (setup.sh skips `install_profile
# shared` when it detects the board): the full shared stack -- kokoro TTS, the
# llama.cpp clone, the desktop stows, the Framework daemon -- is too much for a
# 1 GB card. What the board actually uses lives here, in the same shape as the
# termux variant: a small package set, the git config, and the agent configs
# (pi, opencode, herdr) pointed at the LLM box on the LAN.
source "$HOME/dotfiles/utils.sh"

echo "Setting up Raspberry Pi 3 environment..."

sudo apt-get update -y

# Base tools. git first: the setup.sh submodule step and everything after it
# assume git, and the Pi image does not ship it.
install git
install curl
install wget
install jq # pi-llm-source and the pi package installer need it
install tree
install htop
install_pkg ripgrep # binary is rg; the Debian package is named ripgrep
install fzf
# `install nvim neovim`, not `install neovim`: the Debian package ships only
# /usr/bin/nvim, so a `command -v neovim` check never succeeds and apt would
# re-run on every dotfiles_update.
install nvim neovim
install tmux

# git identity + the alias set (git b, git aa, git gs, ...) -- the same function
# the shared setup calls, so both paths stay in sync.
install_git_config

# pi (coding agent) config, same shape as the shared setup: seed the machine-local
# model files, link the skills one at a time, stow the package. The seed's
# llamacpp-remote provider already points at the LLM box (oli-llms.local:7070),
# which the board reaches over mDNS -- verified with GET /health from the Pi.
#
# The pi binary itself is NOT installed here (no variant installs it): the board
# needs Node.js 22.19+, which is out of band. Install it, then re-run setup to
# link the packages settings.json declares.
if [[ ! -f "$DOT_DIR/configs/pi/.pi/agent/models.json" ]]; then
  cp "$DOT_DIR/configs/pi/.pi/agent/models.seed.json" \
     "$DOT_DIR/configs/pi/.pi/agent/models.json"
  echo -e "${INFO}seeded ${NORM}pi models.json"
fi
if [[ ! -f "$DOT_DIR/configs/pi/.pi/agent/models-store.json" ]]; then
  cp "$DOT_DIR/configs/pi/.pi/agent/models-store.seed.json" \
     "$DOT_DIR/configs/pi/.pi/agent/models-store.json"
  echo -e "${INFO}seeded ${NORM}pi models-store.json"
fi
unfold_dir "$HOME/.pi/agent/skills"
stow_link pi
# defaultProvider/defaultModel are machine state, stripped in git (same filter
# the shared setup registers).
git -C "$DOT_DIR" config filter.pi-settings.clean "jq 'del(.defaultProvider, .defaultModel)'"
"$DOT_DIR/configs/pi/setup.sh"

stow_link tmux

# opencode: same seed-then-stow shape as pi. The seed's llamacpp provider already
# points at the LLM box (oli-llms.local:7070), and the llm-source apply step in
# setup.sh re-points both pi's and opencode's providers when the user picks remote.
if [[ ! -f "$DOT_DIR/configs/opencode/.config/opencode/opencode.json" ]]; then
  cp "$DOT_DIR/configs/opencode/.config/opencode/opencode.seed.json" \
     "$DOT_DIR/configs/opencode/.config/opencode/opencode.json"
  echo -e "${INFO}seeded ${NORM}opencode.json"
fi
stow_link opencode

# herdr: the live config.toml is machine state (the server rewrites it, `herdr
# update` regenerates it), git-ignored and seeded from the tracked seed only
# when absent -- same as the shared setup.
if [[ ! -f "$DOT_DIR/configs/herdr/.config/herdr/config.toml" ]]; then
  mkdir -p "$DOT_DIR/configs/herdr/.config/herdr"
  cp "$DOT_DIR/configs/herdr/config.seed.toml" \
     "$DOT_DIR/configs/herdr/.config/herdr/config.toml"
  echo -e "${INFO}seeded ${NORM}herdr config.toml"
fi
# Older setups registered a clean filter for that file; drop it.
git -C "$DOT_DIR" config --remove-section filter.herdr-config 2>/dev/null || true
git -C "$DOT_DIR" config --remove-section filter.herdr-theme 2>/dev/null || true
stow_link herdr
# The keymap has one source for every platform (configs/herdr/keys.toml);
# ensure-keys copies its [keys] table into the live config.
if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" ensure-keys
fi

# The board has no local router: pi opens on the LLM box's qwen3.8 through the
# llamacpp-remote provider. Only a fallback -- when the user has answered
# bin/pi-llm-source (setup.sh asks once, before this variant), that answer wins:
# setup.sh applies it after every variant, the same way termux and osx do.
llm_source_conf="$HOME/.pi/agent/llm-source.conf"
if [[ ! -f "$llm_source_conf" ]]; then
  pi_set_default_model llamacpp-remote qwen3.8
fi

echo "Raspberry Pi 3 setup complete!"
echo "To run the pi agent on the board: install Node.js 22.19+, then"
echo "  npm install -g --ignore-scripts @earendil-works/pi-coding-agent"
echo "and re-run setup.sh so its packages get linked."
echo "The herdr and opencode binaries are not installed here either; the"
echo "configs are linked, and the harnesses work once their binaries exist."
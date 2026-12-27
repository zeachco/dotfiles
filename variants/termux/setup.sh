#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

echo "Setting up Termux environment..."

# Update package lists
pkg update -y

# Core development tools
install git
install gh
install curl
install wget
install tree
install jq
script_install rg pkg install -y ripgrep
install fzf
install zsh
install fish
# `install nvim neovim`, not `install neovim`: the check tests for the COMMAND
# the package ships (`nvim`), and `neovim` as a command never exists, so
# `install neovim` reported neovim missing and re-ran pkg install on every run.
install nvim neovim
install htop

# Android-specific packages (check if already available)
exists termux-setup-storage || install termux-api
exists termux-info || install termux-tools

# Set up storage access (only if not already set up)
if [ ! -d ~/storage ]; then
    echo "Setting up storage access..."
    termux-setup-storage
else
    echo "Storage access already configured"
fi

# Set default shell to zsh if available (Termux doesn't have chsh)
if command -v zsh >/dev/null 2>&1; then
    if [ "$SHELL" != "$(which zsh)" ]; then
        echo "To set zsh as default shell, add this to your ~/.bashrc:"
        echo "exec zsh"
    fi
fi

# Point this phone's AI clients at the LLM box on this LAN (10.0.0.215:7070).
# The shared setup seeds pi's models.json and opencode.json from tracked templates
# whose remote llamacpp provider is the Arch box (ai.local:7080),
# which the phone cannot resolve. Both files are gitignored machine state, so rewrite
# the provider URL here, on every run, the way pi_set_default_model re-applies the
# model pick. Only a provider already present in the file is touched; when the box is
# unreachable the client keeps its existing models, and a later llamacpp-sync fills in
# whatever the router serves.
#
# setup.sh already asked which box this phone uses (bin/pi-llm-source) and applies that
# answer after this variant. When the answer exists it wins: these defaults are only
# the fallback for a run with no answer (no terminal, or the question was skipped).
llm_source_conf="$HOME/.pi/agent/llm-source.conf"
LLM_BOX_URL="http://10.0.0.215:7070/v1"

pi_models="$DOT_DIR/configs/pi/.pi/agent/models.json"
if [[ ! -f "$llm_source_conf" ]] && [[ -f "$pi_models" ]] && jq -e '.providers["llamacpp-remote"]' "$pi_models" >/dev/null 2>&1; then
  if [[ "$(jq -r '.providers["llamacpp-remote"].baseUrl // empty' "$pi_models")" != "$LLM_BOX_URL" ]]; then
    tmp="$(mktemp)"
    if jq --arg url "$LLM_BOX_URL" '.providers["llamacpp-remote"].baseUrl = $url' \
         "$pi_models" >"$tmp"; then
      cat "$tmp" >"$pi_models"
      echo -e "${INFO}pi ${NORM}llamacpp-remote -> $LLM_BOX_URL"
    fi
    rm -f "$tmp"
  fi
fi

# opencode's provider for the same box is named `llamacpp` in its seed (the Mac's
# remote), so the phone gets the same re-point there; its default model is already
# llamacpp/qwen3.8.
opencode_json="$DOT_DIR/configs/opencode/.config/opencode/opencode.json"
if [[ ! -f "$llm_source_conf" ]] && [[ -f "$opencode_json" ]] && jq -e '.provider["llamacpp"].options' "$opencode_json" >/dev/null 2>&1; then
  if [[ "$(jq -r '.provider["llamacpp"].options.baseURL // empty' "$opencode_json")" != "$LLM_BOX_URL" ]]; then
    tmp="$(mktemp)"
    if jq --arg url "$LLM_BOX_URL" '.provider["llamacpp"].options.baseURL = $url' \
         "$opencode_json" >"$tmp"; then
      cat "$tmp" >"$opencode_json"
      echo -e "${INFO}opencode ${NORM}llamacpp -> $LLM_BOX_URL"
    fi
    rm -f "$tmp"
  fi
fi

# pi opens on the box's Qwen3.8 27B. The auto alias (llamacpp-auto/auto) runs on
# :7080, which the box binds to loopback only, so the phone cannot use it: qwen3.8 is
# the model the :7070 router serves that the phone should open on.
if [[ ! -f "$llm_source_conf" ]]; then
  pi_set_default_model llamacpp-remote qwen3.8
fi

# herdr: the official release binaries are static non-PIE Linux ELF files and
# Android refuses to execute them from app storage; building libghostty-vt on
# the phone needs Zig, whose aarch64-linux build is non-PIE too (and zig spawns
# LLD as a child process, which the kernel blocks under qemu-user). Install the
# cross-compiled aarch64-linux-android build the termux fork publishes instead;
# bin/herdr-termux tells the whole story and checks the sha256.
"$DOT_DIR/bin/herdr-termux" ||
  echo -e "${WARN}herdr install failed; the configs are linked and herdr works once the binary exists${NORM}"

# Herdr's live config is machine state (the server rewrites it, `herdr update`
# regenerates it), git-ignored and seeded only when absent -- the same remedy
# the shared setup uses, but the phone has no Stow link for configs/herdr, so
# seed ~/.config/herdr directly. The shared setup ran herdr-config only when
# the binary already existed; on a first run it appears only now.
seed_file "$DOT_DIR/configs/herdr/config.seed.toml" \
  "$HOME/.config/herdr/config.toml" \
  "herdr config.toml"
if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" ensure-keys
  "$DOT_DIR/bin/herdr-config" sync-theme
  "$DOT_DIR/bin/herdr-config" ensure-los-status
fi

# opencode: the same exec problem as herdr -- the official npm package ships
# only darwin/linux/windows binaries, and the musl linux-arm64 one is a static
# non-PIE ELF that Android refuses to exec from app storage. The glibc build
# needs a loader Termux does not have. bin/opencode-termux installs the native
# Android build the murafdev/opencode-termux port publishes in CI, checking the
# sha256 and the PIE/bionic linkage. The config is already seeded by the shared
# setup and re-pointed above; keep ~/.config/opencode a real directory so Stow
# links each tracked entry on its own and opencode's state files (auth, storage)
# stay out of the repo, then Stow the package as the Arch and rpi3 variants do.
"$DOT_DIR/bin/opencode-termux" ||
  echo -e "${WARN}opencode install failed; the configs are linked and opencode works once the binary exists${NORM}"
unfold_dir "$HOME/.config/opencode"
stow_link opencode

echo "Termux setup complete!"
echo "Don't forget to:"
echo "1. Install Termux:API app from F-Droid for enhanced functionality"
echo "2. Grant storage permissions when prompted"
echo "3. Restart your terminal session"

#!/usr/bin/env bash
# shellcheck source=/dev/null  # the repo lives at $HOME/dotfiles on the Mac, not next to this file
source "$HOME/dotfiles/utils.sh"

if [ -d "$HOME/.oh-my-zsh" ]; then
  echo "ohmyzsh is already installed"
else
  echo "installing ohmyzsh..."
  yes | sh -c "$(curl -fsSL https://raw.githubusercontent.com/ohmyzsh/ohmyzsh/master/tools/install.sh)"
  source ~/.zshrc
fi

if needs brew; then
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
  # A fresh install is not on this shell's PATH yet, so every brew call below
  # would fail. Put it there: brew can live in different locations (Apple
  # Silicon vs Intel vs a custom prefix), so ask brew itself once found.
  if [[ -x /opt/homebrew/bin/brew ]]; then
    eval "$(/opt/homebrew/bin/brew shellenv)"
  elif [[ -x /usr/local/bin/brew ]]; then
    eval "$(/usr/local/bin/brew shellenv)"
  elif command -v brew >/dev/null 2>&1; then
    eval "$(brew shellenv)"
  fi
fi

# Install tiles (profile.toml stack `tiles`, see bin/dotfiles-stack)
if stack_enabled tiles; then
  [[ -d /Applications/Tiles.app ]] || brew install tiles
fi

if needs devbox; then
  curl -fsSL https://get.jetify.com/devbox | bash
fi

# JetBrains Mono Nerd Font (alacritty terminal font)
if ! brew list --cask font-jetbrains-mono-nerd-font &>/dev/null; then
  echo -e "${WARN}installing ${NORM}font-jetbrains-mono-nerd-font..."
  brew install --cask font-jetbrains-mono-nerd-font
fi

if needs nvim; then
  brew install --HEAD neovim
fi

if needs colima; then
  brew install colima
fi

# arg 1 is the brew namespace, arg 2 is the Application namespace
function force_install {
  if needs "$1"; then
    install "$1"
  fi
  # Always unquarantine (macOS updates can re-quarantine apps)
  xattr -d com.apple.quarantine /Applications/$2.app 2>/dev/null || echo "$2 already authorized"
}

force_install alacritty Alacritty
force_install chromium Chromium

# SketchyBar setup
if needs sketchybar; then
  brew trust --formula felixkratz/formulae/sketchybar
  brew tap FelixKratz/formulae
  brew install sketchybar
  # Install default Hack Nerd Font
  brew install --cask font-hack-nerd-font
fi

# Install blueutil for bluetooth control in sketchybar
needs blueutil && install blueutil

stow_link sketchybar
stow_link aerospace
stow_link alacritty
stow_link alacritty-osx
stow_link herdr
stow_link nvim
install himalaya        # CLI email client
install slack slack-cli # Slack CLI (the cask `slack-cli` ships the `slack` command)

# The shared profile already ran herdr-config, but that was before the Stow
# link existed; re-apply so the keymap and theme land in the linked file.
if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" ensure-keys
  "$DOT_DIR/bin/herdr-config" sync-theme
fi

# Follow the macOS appearance: dark -> dracula, light -> catppuccin-latte.
# A launchd agent runs bin/theme-auto when macOS changes mode.
"$DOT_DIR/bin/theme-auto" install || echo "theme-auto: install failed, continuing"

# pi opens on the `auto` alias (:7080), the same as the
# Arch box: one endpoint that resolves to a model this Mac can serve now, so the session
# does not name a fixed model. The los daemon serves the alias (llamacpp/los/setup.sh
# installs its agent and retires the old node auto router agent).
# If bin/pi-llm-source is set to `remote`, it replaces this pick after the variant runs.
# Both keys are git-stripped (filter.pi-settings); see pi_set_default_model in utils.sh.
pi_set_default_model llamacpp-auto auto

# Generate alacritty os.toml with the absolute herdr path
# Alacritty uses execve(2) which doesn't search PATH, so we need absolute paths
# herdr with no args launches or attaches to the persistent session
HERDR_PATH=$(which herdr 2>/dev/null || echo "$HOME/.local/bin/herdr")

# Launch through an interactive login shell so the herdr *server* inherits a
# real PATH. Alacritty starts from launchd with PATH=/usr/bin:/bin:/usr/sbin:
# /sbin, the client spawns the server as a child, and the server hands its own
# environment to every plugin command and [[keys.command]] entry. Without this,
# anything outside those four directories fails to spawn with "No such file or
# directory (os error 2)" (visible in `herdr plugin log`).
#
# Both flags are load-bearing, and -i is the subtle one: zsh sources ~/.zshrc
# only for *interactive* shells, and ~/.zshrc is where every PATH export lives
# (bun, ~/.local/bin, gcloud) because ~/.zshenv is empty and there is
# no ~/.zprofile. A plain `-l -c` therefore gets only path_helper's PATH, which
# does carry /opt/homebrew/bin -- so `gh` and the brew binaries resolve and the
# server looks fixed, while `bun` alone still fails and takes every PR Tracker
# hook and action with it. Verify a change here from a clean environment, not
# from an inherited one:
#   env -i HOME="$HOME" PATH=/usr/bin:/bin:/usr/sbin:/sbin \
#     "$SHELL" -l -i -c 'command -v bun'
#
# Pane shells were never affected: terminal.shell_mode = "auto" already makes
# them interactive login shells on macOS, which is why $PATH looks fine inside
# a pane. A PATH change reaches the server only when Alacritty is relaunched --
# restarting the server alone respawns it from the client's stale environment.
LOGIN_SHELL="${SHELL:-/bin/zsh}"

rm -f ~/.config/alacritty/os.toml
cat >~/.config/alacritty/os.toml <<EOF
[terminal.shell]
program = "$LOGIN_SHELL"
args = ["-l", "-i", "-c", "exec '$HERDR_PATH'"]
EOF

# call `defaults delete <property>` to reset to default
defaults write NSGlobalDomain NSWindowResizeTime -float 0.001
defaults write NSGlobalDomain NSAutomaticWindowAnimationsEnabled -bool false
defaults write -g QLPanelAnimationDuration -float 0
defaults write com.apple.dock launchanim -bool false
defaults write com.apple.finder DisableAllAnimations -bool true
defaults write com.apple.dock springboard-show-duration -float .1
defaults write com.apple.dock springboard-hide-duration -float .1
defaults write com.apple.dock expose-animation-duration -float 0.1
# Allows grab windows with Ctrl+CMD
defaults write -g NSWindowShouldDragOnGesture -bool true

# All llama.cpp setup (brew install, router install; models are downloaded on
# demand by los's huggingface addon) lives in llamacpp/.
# Skipped when the `llamacpp` job runs it in a parallel Herdr workspace (bin/dotfiles-job),
# and when the profile.toml stack says this box does not want it (bin/dotfiles-stack).
if [[ -z "${DOTFILES_SKIP_LLAMACPP:-}" ]] && stack_enabled llamacpp; then
  bash "$DOT_DIR/llamacpp/osx/setup.sh"
fi

# vLLM (vllm-metal) beside llama.cpp: brew install + an idle launchd agent. It
# downloads no model. Set DOTFILES_SKIP_VLLM=1 to skip it, or turn off the
# profile.toml stack `vllm` (bin/dotfiles-stack). See vllm/README.md.
if [[ -z "${DOTFILES_SKIP_VLLM:-}" ]] && stack_enabled vllm; then
  bash "$DOT_DIR/vllm/osx/setup.sh"
fi

# Must stay last: the Stow relinks above leave a running Alacritty reloaded
# against a half-written config, which drops the Nerd Font. See
# nudge_alacritty_reload in utils.sh.
nudge_alacritty_reload

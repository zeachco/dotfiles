#!/usr/bin/env bash

DOT_DIR="$HOME/dotfiles"
USER_SOURCE_FILE=~/.profile

# colors
FAIL="\033[0;31m"
PASS="\033[0;32m"
WARN="\033[0;33m"
INFO="\033[0;34m"
NORM="\033[0m"

# Profile target
if [[ $SHELL == *bash* ]]; then
  if [[ -f ~/.bashrc ]]; then
    USER_SOURCE_FILE=~/.bashrc
  elif [[ -f ~/.bash_profile ]]; then
    USER_SOURCE_FILE=~/.bash_profile
  elif [[ -f ~/.bash_login ]]; then
    USER_SOURCE_FILE=~/.bash_login
  elif [[ -f ~/.profile ]]; then
    USER_SOURCE_FILE=~/.profile
  fi
elif [[ $SHELL == *zsh* ]]; then
  USER_SOURCE_FILE=~/.zshrc
fi
touch "$USER_SOURCE_FILE"

INSTALLED_PROFILES=()

function install_profile {
  # local, all of them: setup.sh keeps the detected variant in its own global
  # `variant`. Without `local` the first call (shared) overwrote that global,
  # so the OS profile was never installed and shared ran twice.
  local variant="$1"
  local profile_path="variants/$variant"
  local profile_filename tmp_profile

  echo -e "${INFO}check ${NORM}$variant dependencies..."
  $SHELL "$DOT_DIR/$profile_path/setup.sh"

  profile_filename="$HOME/.dotfiles_$variant"

  # Write to a temp file and mv over the old one so a shell opened mid-update
  # always sources either the old or the new profile, never nothing.
  tmp_profile="$(mktemp "$profile_filename.XXXXXX")"
  cp "$DOT_DIR/$profile_path/profile.sh" "$tmp_profile"
  mv -f "$tmp_profile" "$profile_filename"

  echo -e "${INFO}link ${NORM}$profile_filename"
  INSTALLED_PROFILES+=("$variant")
}

# Remove profiles and source hooks that this run did not install. Runs last so
# the previous profiles stay sourceable for the whole update.
function clean_imports {
  local old_file variant keep installed profile_filename tmp_source
  for old_file in "$HOME"/.dotfiles_*; do
    [[ -f "$old_file" ]] || continue
    variant="${old_file##*/.dotfiles_}"
    keep=false
    for installed in "${INSTALLED_PROFILES[@]}"; do
      [[ "$installed" == "$variant" ]] && keep=true
    done
    if [[ $keep == false ]]; then
      echo -e "${WARN}removing old ${NORM}$old_file"
      rm -f "$old_file"
    fi
  done

  cp -f "$USER_SOURCE_FILE" "$USER_SOURCE_FILE.backup"
  tmp_source="$(mktemp "$USER_SOURCE_FILE.XXXXXX")"
  sed '/zeachco-dotfiles/d' "$USER_SOURCE_FILE.backup" >"$tmp_source"
  for variant in "${INSTALLED_PROFILES[@]}"; do
    profile_filename="$HOME/.dotfiles_$variant"
    echo "[[ -f $profile_filename ]] && source $profile_filename # zeachco-dotfiles $variant" >>"$tmp_source"
  done
  mv -f "$tmp_source" "$USER_SOURCE_FILE"
}

function print_needs {
  echo -e "${WARN}missing ${NORM}$1"
}

function print_exists {
  echo -e "${PASS}found ${NORM}$1"
}

# `exists`/`needs` print only the "missing" line on purpose: they run once per package on
# every dotfiles_update, so a "found" line each would bury the output that matters.
function exists {
  if command -v "$1" >/dev/null 2>&1; then
    return 0
  else
    print_needs $1
    return 1
  fi
}

function needs {
  if ! command -v "$1" >/dev/null 2>&1; then
    print_needs $1
    return 0
  else
    return 1
  fi
}

# NixOS: packages are installed into the user's `nix profile` (imperative, so the
# shared `install`/`install_pkg` calls keep working). System-level state (login
# shell, fonts, services) is declarative and lives in variants/nixos/dotfiles.nix.
function is_nixos() {
  [[ -f /etc/NixOS ]] || grep -q '^ID=nixos' /etc/os-release 2>/dev/null
}

# `nix profile` needs the nix-command + flakes experimental features. A stock
# NixOS install has them off, and the shared profile runs before the nixos
# variant writes them to ~/.config/nix/nix.conf, so pass the flag explicitly.
function nix_cmd() {
  nix --extra-experimental-features "nix-command flakes" "$@"
}

# `nix profile list` prints one "Name: <pkg>" line per entry (nix >= 2.20); older
# versions print the flake attribute, which ends in ".<pkg>". nix colors the
# Name value even when piped, so strip ANSI escapes before matching; the
# "Flake attribute" line carries no color and ends in ".<pkg>" (or
# ".nvtopPackages.full"-style for attribute-path installs).
function nix_profile_has() {
  local esc
  esc=$(printf '\033')
  nix_cmd profile list 2>/dev/null |
    sed "s/${esc}\[[0-9;]*m//g" |
    grep -qE "^Name: +$1\$|nixpkgs#$1\$|\.$1\$"
}

# nix >= 2.26 renamed `nix profile install` to `add` and warns on the old name.
function nix_profile_install() {
  if nix_cmd profile add --help >/dev/null 2>&1; then
    nix_cmd profile add "nixpkgs#$1"
  else
    nix_cmd profile install "nixpkgs#$1"
  fi
}

# The one place that knows each manager's install verb: callers decide *whether*, this
# decides *how*. Private to utils.sh. Bash 3.2 / macOS / zsh: this file is sourced by the
# llamacpp installers and by the zsh profiles, so no arrays, no ${var,,}, no mapfile.
function _pkg_install() {
  local pkg_name="$1"

  # Check for Termux environment first
  if [[ -n "${TERMUX_VERSION:-}" ]] || [[ "${PREFIX:-}" == *"com.termux"* ]]; then
    pkg install -y "$pkg_name"
  elif is_nixos; then
    nix_profile_install "$pkg_name"
  elif command -v apt &>/dev/null; then
    sudo apt install -y "$pkg_name"
  elif command -v pacman &>/dev/null; then
    pacman_wait_lock
    sudo pacman -S "$pkg_name" --needed --noconfirm
  elif command -v brew &>/dev/null; then
    brew install "$pkg_name"
  else
    echo -e "${FAIL} I don't know how to install $pkg_name ${NORM}"
  fi
}

function install() {
  name="$1"
  pkg_name="${2:-$1}"

  if needs "$name"; then
    echo -e "${WARN}installing ${NORM}$pkg_name..."
    sleep 1
    _pkg_install "$pkg_name"
  fi
}

# Same as `install` but asks the package manager whether the package is present instead
# of looking for a command of the same name. Needed for anything that ships no binary
# (headers, libraries, plugins): `command -v vulkan-headers` can never succeed, so
# `install vulkan-headers` re-ran pacman on every dotfiles_update.
# The ladder below only asks "is it already there?" and returns 0 when it is; every other
# case falls through to the one shared install path. Unknown manager reports and stops.
function install_pkg() {
  pkg_name="$1"

  if [[ -n "${TERMUX_VERSION:-}" ]] || [[ "${PREFIX:-}" == *"com.termux"* ]]; then
    dpkg-query -W -f='${Status}' "$pkg_name" 2>/dev/null | grep -q "ok installed" && return 0
  elif is_nixos; then
    nix_profile_has "$pkg_name" && return 0
  elif command -v apt &>/dev/null; then
    dpkg-query -W -f='${Status}' "$pkg_name" 2>/dev/null | grep -q "ok installed" && return 0
  elif command -v pacman &>/dev/null; then
    pacman -Q "$pkg_name" &>/dev/null && return 0
  elif command -v brew &>/dev/null; then
    brew list "$pkg_name" &>/dev/null && return 0
  else
    echo -e "${FAIL} I don't know how to install $pkg_name ${NORM}"
    return 0
  fi

  print_needs "$pkg_name"
  echo -e "${WARN}installing ${NORM}$pkg_name..."
  _pkg_install "$pkg_name"
}

# Dev-machine tool gates shared by the archlinux and nixos setups. rpi3 keeps
# its own path (a pinned arm64 tarball: Debian's package is too old for
# LazyVim), so these two never see it.

# neovim 0.8+ gate. Prints what it finds; when nvim is missing or older than
# 0.8 it installs the neovim package. The old inline copies differed only in
# the install call -- `install neovim` (arch) vs `install nvim neovim`
# (nixos) -- and the two-arg form only fires when the nvim COMMAND is
# missing, so on NixOS a present-but-old nvim was never upgraded. `install
# neovim` fires whenever the gate fails: no `neovim` binary exists (the
# package ships `nvim`), so the package installs. Old or missing, install.
function ensure_neovim() {
  local cur
  cur=$(nvim --version 2>/dev/null | head -n 1 | awk '{print $2}' || echo "0.0.0")
  if [ "$(echo "${cur} v0.8" | tr " " "\n" | sort -V | tail -n 1)" = "${cur}" ]; then
    print_exists "neovim $cur"
  else
    print_needs "neovim 0.8+"
    install neovim
  fi
}

# VictorMono Nerd Font gate, same two setups. Checks the font FILE (not just
# the directory) and falls back to fontconfig's registry, so a system-wide
# install also counts and a deleted file is caught. Downloads into
# ~/.local/share/fonts, which needs no nixos-rebuild on NixOS (unlike
# fonts.packages in dotfiles.nix), and refreshes the cache when fc-cache
# exists. The old arch copy cd'd into the font dir with `|| exit 1`; the full
# path below has no such exit.
function ensure_victormono_font() {
  local font_dir="$HOME/.local/share/fonts/VictorMono"
  local font_file="$font_dir/VictorMono Nerd Font Complete.ttf"
  if [ -f "$font_file" ] || { command -v fc-list &>/dev/null && fc-list | grep -qi victormono; }; then
    print_exists "VictorMono Font"
  else
    print_needs "VictorMono Font"
    mkdir -p "$font_dir"
    curl -fLo "$font_file" "https://github.com/ryanoasis/nerd-fonts/raw/HEAD/patched-fonts/VictorMono/VictorMonoNerdFont-Regular.ttf"
    if command -v fc-cache &>/dev/null; then fc-cache -f -v; fi
  fi
}

# git identity + the global alias set (git b, git aa, git gs, git gl, ...). The
# shared setup and the minimal variants (rpi3) both call it, so every box gets
# the same git config from one copy. Asks for name/email once, when unset.
function install_git_config() {
  configureGitIdentity() {
    echo "Email for git config: "
    read -r git_email
    echo "Full name for git config: "
    read -r git_name
    # Quoted: a full name has spaces, and an unquoted value would split into
    # several git config arguments ("multiple values" error) or glob-expand.
    git config --global --replace-all user.email "$git_email"
    git config --global --replace-all user.name "$git_name"
  }

  foundEmail=$(git config --list | grep email)

  if [[ $foundEmail != *"@"* ]]; then
    configureGitIdentity
  fi

  git config --global --replace-all credential.helper cache
  git config --global --replace-all color.ui auto
  git config --global --replace-all alias.b "branch -a"
  git config --global --replace-all alias.aaa "add . --all && commit --amend --no-edit"
  git config --global --replace-all alias.rbi "rebase upstream/master -i"
  git config --global --replace-all alias.aa "add -A"
  git config --global --replace-all alias.d "diff"
  git config --global --replace-all alias.s "status"
  git config --global --replace-all alias.co "checkout"
  git config --global --replace-all alias.cp "cherry-pick"
  git config --global --replace-all alias.ci "commit"
  git config --global --replace-all alias.rb "rebase -i"
  git config --global --replace-all alias.p "pull"
  git config --global --replace-all alias.pp "push"
  git config --global --replace-all alias.fa "fetch --all"
  git config --global --replace-all alias.fu "fetch upstream"
  git config --global --replace-all alias.rh "reset --hard"
  git config --global --replace-all alias.mt "mergetool"
  git config --global --replace-all core.editor "nvim"
  git config --global --replace-all push.default "tracking"
  git config --global --replace-all alias.l "log --oneline --graph"
  git config --global --replace-all pull.rebase true
  git config --global --replace-all init.defaultBranch main
}

# ---- stacks: which optional parts of the setup this box wants ---------------
# profile.toml (repo root; untracked, machine-local like pi's models.json)
# answers "which stacks does this box want?": kokoro (TTS), listen (STT),
# llamacpp (router), bigscreen (Plasma TV), tiles
# (macOS), vllm (macOS), phone (adb webcam/second screen). The wizard that
# writes it is bin/dotfiles-stack (fzf); setup.sh asks once, after the minimal
# install, and never again while the file exists. The catalog (names, previews,
# per-box availability) lives in bin/dotfiles-stack, not here.
#
# The file is a restricted TOML subset, readable with bash 3.2 + grep: one
# `key = true|false` per line.
#
# A missing file OR a missing key means "install what the box supports" (the
# pre-wizard behavior), so a box that never answered keeps working exactly as
# before. Only an explicit `id = false` turns a stack off.

PROFILE_TOML="$DOT_DIR/profile.toml"

# The value of `id = ...` in profile.toml: comment, quotes, brackets and
# whitespace and TOML punctuation stripped. Prints nothing
# when the file or the key is missing. Private to utils.sh.
function _profile_value() {
  local id="$1" line
  [[ -f "$PROFILE_TOML" ]] || return 0
  line="$(grep -E "^[[:space:]]*${id}[[:space:]]*=" "$PROFILE_TOML" 2>/dev/null | head -n 1)"
  [[ -n "$line" ]] || return 0
  # strip an inline comment first (a hand-written `false # not wanted` must not
  # parse as truthy), then the key, then the TOML punctuation.
  printf '%s\n' "$line" | sed 's/#.*//; s/^[^=]*=//' | tr -d ' \t"[]'
}

# True when the stack is enabled in profile.toml. Missing file or key = legacy
# behavior (on); only an explicit `id = false` turns a stack off.
function stack_enabled() {
  local id="$1" val
  val="$(_profile_value "$id" | tr -d ',')"
  [[ -n "$val" ]] || return 0
  case "$val" in
  false | False | FALSE | 0) return 1 ;;
  *) return 0 ;;
  esac
}

# Ask which stacks this box wants, but only while the answer does not exist:
# profile.toml is the state, and once written it is never re-asked on its own
# (re-ask on purpose with `dotfiles_update --setup`).
# Always opens the wizard when the file is missing -- no silent skip.
function stack_ask_if_missing() {
  [[ -f "$PROFILE_TOML" ]] && return 0
  echo -e "${INFO}stacks${NORM} which of these does this box want? (the picker follows: tab marks, enter writes profile.toml, esc keeps the defaults)"
  bash "$DOT_DIR/bin/dotfiles-stack" setup
}

# script_install <cmd> [args...] -- runs the command only when `cmd` is not on
# PATH. Args go through as argv, never through eval.
function script_install() {
  local name="$1"
  shift

  if needs "$name"; then
    echo -e "${WARN}installing ${NORM}$name..."
    echo -e "${INFO}running ${NORM}$*"
    "$@"
  fi
}

# Create a Python venv under ~/.local/share for a bin/ runtime that needs an
# interpreter the OS does not ship. The local speech runtimes (`ai-say`, `listen`)
# pin torch==2.5.1+cpu, whose last wheels are cp312, while Arch only ever ships
# the current Python -- so the interpreter comes from a version manager instead:
# mise (already this user's) or uv (which can fetch its own).
# Providers are tried in order and a failed provider falls through to the next;
# the venv is cleaned up between attempts.
# Idempotent: once the venv interpreter exists the caller decides what is missing.
#   install_python_venv <name> <version>   ->  ~/.local/share/<name>/bin/python
function install_python_venv() {
  name="$1"
  version="$2"
  venv="$HOME/.local/share/$name"

  if [[ -x "$venv/bin/python" ]]; then
    return 0
  fi

  echo -e "${WARN}creating ${NORM}$venv (python$version)..."

  # NixOS: mise can't build CPython (no system libs on PATH) and prebuilt
  # interpreters can't run (stub-ld, no nix-ld); nixpkgs is always present, so
  # use its pythonXY. pip-installed wheels inside the venv still work.
  if is_nixos && command -v nix >/dev/null 2>&1; then
    local nixpkg
    nixpkg="python${version//./}" # 3.11 -> python311
    if nix_cmd run "nixpkgs#$nixpkg" -- -m venv "$venv"; then
      return 0
    fi
    rm -rf "$venv"
  fi

  if command -v mise >/dev/null 2>&1; then
    if mise x "python@$version" -- python -m venv "$venv"; then
      return 0
    fi
    rm -rf "$venv"
  fi
  if command -v uv >/dev/null 2>&1; then
    # --seed keeps pip in the venv; uv omits it by default
    if uv venv --python "$version" --seed "$venv"; then
      return 0
    fi
    rm -rf "$venv"
  fi
  if command -v "python$version" >/dev/null 2>&1; then
    if "python$version" -m venv "$venv"; then
      return 0
    fi
    rm -rf "$venv"
  fi

  echo -e "${FAIL}no way to get python$version: install mise, uv or nix first${NORM}"
  return 1
}

function ensure_current_theme() {
  local package="$1"
  local current_theme="$DOT_DIR/themes/current"
  local default_theme="$DOT_DIR/themes/catppuccin-latte"

  if [[ ! -d "$current_theme" ]]; then
    mkdir -p "$DOT_DIR/themes"
    cp -R "$default_theme" "$current_theme"
  fi

  case "$package" in
  nvim)
    local colorscheme
    colorscheme=$(sed -n 's/^[[:space:]]*colorscheme = "\([^"]*\)".*/\1/p' "$current_theme/neovim.lua" | tail -n 1)
    if [[ -n "$colorscheme" ]]; then
      [[ -f "$DOT_DIR/configs/nvim/.config/nvim/theme-light" ]] || printf '%s\n' "$colorscheme" >"$DOT_DIR/configs/nvim/.config/nvim/theme-light"
      [[ -f "$DOT_DIR/configs/nvim/.config/nvim/theme-dark" ]] || printf '%s\n' "$colorscheme" >"$DOT_DIR/configs/nvim/.config/nvim/theme-dark"
    fi
    ;;
  esac
}

# Make $1 a real directory before stowing the package that owns it. When a
# target is missing, Stow "folds" it: one link to the package directory instead
# of a directory of links. That is wrong for the harness homes (~/.claude,
# ~/.codex, ~/.pi/agent hold sessions and credentials) and for their skills
# directories: Claude Code writes .trash/ and synced/ there, Codex its .system/
# bundle, omarchy links its own skills in, railway installs use-railway per box.
# With the directory in place Stow links each tracked entry on its own (one
# link per shared skill) and the machine-local ones stay beside them, out of
# the repo. A folded link left by an earlier layout is replaced; anything
# gitignored that landed in the repo through it has to be moved out by hand.
function unfold_dir() {
  local dir=$1
  [[ -L "$dir" ]] && rm -f "$dir"
  mkdir -p "$dir"
}

# Copy a tracked seed template onto a git-ignored machine-local path, only
# when the target is absent: an existing target is this machine's state and is
# never overwritten. The seeded files live inside the repo and the owning
# harness rewrites them at runtime (pi's model files, opencode's provider
# config, herdr's live config), so the seed has to exist BEFORE stow links the
# package that owns it -- a missing file leaves stow nothing to link, and some
# harnesses cannot repair that later (pi's sync fills models in but never
# creates a provider). $3 is the message to print; it defaults to the target's
# basename.
function seed_file() {
  local src=$1 dst=$2 msg=${3:-}
  [[ -f "$dst" ]] && return 0
  mkdir -p "$(dirname "$dst")"
  cp "$src" "$dst"
  echo -e "${INFO}seeded ${NORM}${msg:-$(basename "$dst")}"
}

function stow_link() {
  local pkg=$1

  install stow
  ensure_current_theme "$pkg"

  echo -e "${INFO}stowing ${NORM}$pkg..."
  # If this fails, stow would run against whatever directory we happen to be in.
  cd "$DOT_DIR/configs" || return 1
  # Remove any regular files that would conflict with stow symlinks. The three
  # patterns mirror stow's three conflict messages (Stow.pm); each capture is
  # anchored on the message's fixed tail so a target path may contain spaces.
  stow --target="$HOME" --simulate --restow "$pkg" 2>&1 |
    sed -n \
      -e 's/.*cannot stow .* over existing target \(.*\) since neither.*/\1/p' \
      -e 's/.*existing target is not owned by stow: \(.*\)/\1/p' \
      -e 's/.*existing target is stowed to a different package: \(.*\) => .*/\1/p' |
    while read -r target; do
      [[ -n "$target" ]] || continue
      # target comes from stow's own output, but the guard is cheap: a path
      # that is absolute or contains a .. segment must never be deleted.
      [[ "$target" == /* || "$target" == *..* ]] && continue
      if [[ -L "$HOME/$target" || -f "$HOME/$target" ]]; then
        rm -f "$HOME/$target"
      elif [[ -d "$HOME/$target" ]]; then
        # ${HOME:?}: an empty $HOME must fail here, not delete a root-level path.
        rm -rf "${HOME:?}/$target"
      fi
    done
  # Use regular stow since we've already removed conflicts
  stow --target="$HOME" "$pkg" 2>&1 || stow --target="$HOME" --restow "$pkg"
}

# Alacritty live-reloads its config (live_config_reload defaults to true), and a
# dotfiles run rewrites that config underneath any running terminal. The churn is
# unavoidable: ~/.config/alacritty/look.toml is owned by *two* Stow packages --
# the shared `alacritty` one (window padding only) and the per-OS
# `alacritty-<os>` one (which is where the Nerd Font family is set) -- so
# stow_link deletes and relinks it on every run. Alacritty debounces the whole
# burst of Stow events into a single reload, which can land while look.toml
# still points at the fontless shared copy. The terminal then falls back to
# Menlo, every Nerd Font glyph turns into a box in nvim's file tree, and it
# stays that way until Alacritty is restarted -- the later os.toml rewrite is
# inside the same debounce window and does not wake the watcher again.
#
# Bumping the mtimes once everything has settled forces one final reload against
# the correct files. Called at the end of a variant's setup, after the last write.
function nudge_alacritty_reload() {
  local dir="$HOME/.config/alacritty"
  [[ -d "$dir" ]] || return 0
  # find rather than a glob: these setup scripts are run through $SHELL, so on a
  # zsh box an unmatched *.toml would abort the function instead of expanding to
  # nothing. touch follows the Stow symlinks and bumps the repo file's mtime,
  # which is what Alacritty's watcher is looking at.
  find "$dir" -maxdepth 1 -name '*.toml' -exec touch {} + 2>/dev/null
  echo -e "${INFO}reloaded ${NORM}alacritty config"
  return 0
}

# ---- pi's startup model, per box ----------------------------------------------------
# pi has ONE global settings.json (~/.pi/agent/settings.json, Stow-linked to the tracked
# configs/pi copy), but its startup model differs per box: the Arch box and the Mac open on
# their own auto router (`llamacpp-auto/auto`), while a machine without a local router
# opens on another box through the `llamacpp-remote` provider. Like Claude Code's "model" key, `defaultProvider`/`defaultModel` are
# machine state inside an otherwise tracked file, so a clean filter strips them in git
# (filter.pi-settings, registered in variants/shared/setup.sh) and each variant states its
# own pick here. pi rewrites this same file itself (/model -> Ctrl+S, /settings, its
# package list), so patching it in place is normal; the variant re-applies the pick on
# every run, which is also what restores it after a `git checkout` clobbers the file.
#
# Idempotent, and it never invents a value: empty args fail instead of writing nulls.
# Writes the repo path, which is the live file's Stow symlink target, so the link itself is
# never replaced by a copy.
function pi_set_default_model() {
  local provider="${1:-}" model="${2:-}"
  local file="${PI_SETTINGS:-$DOT_DIR/configs/pi/.pi/agent/settings.json}"

  if [[ -z "$provider" || -z "$model" ]]; then
    echo -e "${FAIL}pi_set_default_model: need a provider and a model${NORM}"
    return 1
  fi
  if [[ ! -f "$file" ]]; then
    echo -e "${FAIL}no pi settings.json at $file${NORM}"
    return 1
  fi
  if ! command -v jq >/dev/null 2>&1; then
    echo -e "${FAIL}jq is required to set pi's default model${NORM}"
    return 1
  fi

  if [[ "$(jq -r '[.defaultProvider, .defaultModel] | @tsv' "$file" 2>/dev/null)" == "$provider"$'\t'"$model" ]]; then
    echo -e "${INFO}pi default${NORM}  $provider/$model"
    return 0
  fi

  # Soft check only: models.json is machine state and a provider can legitimately be
  # empty for a moment (llamacpp-discover empties one whose port refuses connections),
  # and a default that is not resident still resolves once the router answers.
  local models="${PI_MODELS:-$DOT_DIR/configs/pi/.pi/agent/models.json}"
  if [[ -f "$models" ]] && ! jq -e --arg p "$provider" '.providers[$p] // empty' "$models" >/dev/null 2>&1; then
    echo -e "${WARN}pi has no '$provider' provider in models.json; the default will not resolve until it does${NORM}"
  fi

  # Not `status`: setup scripts run through $SHELL, and in zsh `status` is a read-only
  # special variable. Assigning it aborts the whole script.
  local tmp write_rc=1
  tmp="$(mktemp)"
  # jq keeps existing key order, so the two keys stay where they were.
  if jq --arg p "$provider" --arg m "$model" \
       '.defaultProvider = $p | .defaultModel = $m' "$file" >"$tmp"; then
    # printf, not cp: jq always terminates its output, and the file has no trailing
    # newline -- copying jq's would churn the file (and the diff) on every run.
    printf '%s' "$(cat "$tmp")" >"$file" && write_rc=0
  fi
  rm -f "$tmp"

  if (( write_rc == 0 )); then
    echo -e "${INFO}set ${NORM}pi default model $provider/$model"
  else
    echo -e "${FAIL}could not write $file${NORM}"
  fi
  return "$write_rc"
}

# ---- OS detection: the one place that maps this machine to a variant ----------------
# Shared by setup.sh, herdr_fan_out and bin/dotfiles-job. Prints the variant name
# (osx | nixos | archlinux | rpi3 | termux) or nothing for a Linux with no
# OS-specific profile. Same rules as docs/ARCHITECTURE.md.
function dotfiles_variant {
  # ${var:-} because bin/dotfiles-job runs under set -u.
  if [[ -n "${TERMUX_VERSION:-}" ]] || [[ "${PREFIX:-}" == *"com.termux"* ]]; then
    echo termux
    return
  fi
  case "$(uname -s)" in
  Darwin*) echo osx ;;
  Linux*)
    # NixOS first: it has no pacman/apt, and /etc/NixOS is the distro's own marker.
    if is_nixos; then
      echo nixos
    # Then Arch Linux.
    elif [[ -f /etc/arch-release ]] || command -v pacman &>/dev/null; then
      echo archlinux
    # Then the Raspberry Pi 3: the device-tree model is the marker (the board runs
    # Debian, which would otherwise fall through to no variant at all).
    elif grep -qi 'raspberry pi 3' /proc/device-tree/model 2>/dev/null; then
      echo rpi3
    fi
    ;;
  esac
}

# ---- system update ----------------------------------------------------------------
# Full OS package upgrade. One function so the Arch variant and the parallel
# `sysupdate` job (bin/dotfiles-job) run exactly the same thing.
function system_update {
  echo -e "${WARN}updating system packages...${NORM}"
  if command -v omarchy &>/dev/null; then
    # Omarchy handles its own privilege escalation; -y runs unattended like --noconfirm
    omarchy update -y
  elif command -v pacman &>/dev/null; then
    sudo pacman -Syu --noconfirm
  else
    echo -e "${INFO}no system update step for this OS${NORM}"
  fi
}

# pacman takes one database lock. When the sysupdate job runs next to the profile
# job (herdr_fan_out) every `install` would otherwise die with "unable to lock
# database", so wait for the lock to clear first. A stale lock from a crashed pacman
# is reported, not removed -- that is a decision for a human.
function pacman_wait_lock {
  local lock=/var/lib/pacman/db.lck waited=0
  while [[ -e "$lock" ]]; do
    if ((waited == 0)); then
      echo -e "${INFO}waiting ${NORM}for pacman ($lock held by another process)..."
    fi
    sleep 5
    waited=$((waited + 5))
    if ((waited >= 3600)); then
      echo -e "${FAIL}$lock still held after 1h; remove it by hand if pacman is not running${NORM}"
      return 1
    fi
  done
}

# ---- parallel update inside Herdr ----------------------------------------------------
# When setup.sh runs in a Herdr pane, the long steps run side by side, one Herdr
# workspace each (bin/dotfiles-job): the system update, the llama.cpp rebuild, the
# model download (local-LLM boxes only) and the profile installation. Each job writes
# <rc-dir>/<job>.rc when it exits; this polls those files, prints a summary, closes the
# workspaces of the jobs that passed and leaves a failed one open so its output can be read.
# Returns non-zero when any job failed, and 1 immediately when a workspace disappears
# (closed by hand).
#
# Model choice happens in the visible pane because a picker inside an unfocused workspace
# is a question nobody sees. `--ask` writes the selected recipe rows to a temporary file;
# the download workspace receives those exact rows and does not show another picker.
#
# Opt out with DOTFILES_PARALLEL=0. Never recurses: the profile job runs setup.sh
# with DOTFILES_JOB set, which herdr_fan_out_available refuses.
function herdr_fan_out_available {
  [[ "${DOTFILES_PARALLEL:-1}" != "0" ]] || return 1
  [[ -z "${DOTFILES_JOB:-}" ]] || return 1
  [[ "${HERDR_ENV:-}" = 1 ]] || return 1
  command -v herdr &>/dev/null && command -v jq &>/dev/null || return 1
  herdr status server &>/dev/null
}

# A box where local models run at all: the _hw-gate.sh hardware (Apple Silicon or
# Ryzen AI MAX) and not NixOS (no llama.cpp utilities there). Sourced in a subshell
# so the gate's helpers do not leak into the profile.
function models_box {
  is_nixos && return 1
  (
    . "$DOT_DIR/llamacpp/shared/_hw-gate.sh"
    is_ryzen_ai_max || is_apple_silicon
  )
}

# Print the recorded workspace id (kind=ws) or pane id (kind=pane) of a job.
function herdr_job_id {
  cat "$1/$2.$3"
}

# Open a workspace for one job and start bin/dotfiles-job in it. Records the ids in the
# $rc_dir/<job>.ws and <job>.pane (read back with herdr_job_id; macOS bash 3.2 has no
# associative arrays, so files replace a map). $3 is an env prefix for the command -- the only way to hand a variable
# to a pane, since the pane inherits the Herdr server's environment, not this shell's.
function herdr_start_job {
  local job="$1" rc_dir="$2" prefix="${3:-}" result ws pane
  result=$(herdr workspace create --cwd "$DOT_DIR" --label "dotfiles: $job" --no-focus) || {
    echo -e "${FAIL}herdr workspace create failed for $job${NORM}"
    return 1
  }
  ws=$(echo "$result" | jq -r '.result.workspace.workspace_id')
  pane=$(echo "$result" | jq -r '.result.root_pane.pane_id')
  echo "$ws" >"$rc_dir/$job.ws"
  echo "$pane" >"$rc_dir/$job.pane"
  herdr pane run "$pane" "${prefix}bash '$DOT_DIR/bin/dotfiles-job' $job '$rc_dir'" >/dev/null || {
    echo -e "${FAIL}herdr pane run failed for $job${NORM}"
    return 1
  }
  echo -e "  ${INFO}$job${NORM} -> workspace $ws"
}

function herdr_fan_out {
  local variant jobs=() job rc_dir ask_rc env_prefix models_ask=0
  variant="$(dotfiles_variant)"
  # Model-offer gate, captured before the stacks wizard below writes profile.toml:
  # ask only in setup mode (DOTFILES_SETUP=1, set by dotfiles_update --setup)
  # or on the first run, when profile.toml is missing.
  [[ -n "${DOTFILES_SETUP:-}" || ! -f "$PROFILE_TOML" ]] && models_ask=1
  # The stack question, before any job is built: the llamacpp and profile jobs read
  # profile.toml, and the profile job (which re-runs setup.sh
  # with the skips) must not re-ask it in its own workspace.
  stack_ask_if_missing
  # Same rule for the llama.cpp source question: asked here, in the visible pane, and
  # not again inside the profile job (DOTFILES_JOB stops ask-if-missing). The profile
  # job applies the answer after it stows pi and opencode.
  bash "$DOT_DIR/bin/pi-llm-source" ask-if-missing
  [[ "$variant" == archlinux ]] && jobs+=(sysupdate)
  [[ -n "$variant" && -f "$DOT_DIR/llamacpp/$variant/setup.sh" ]] && stack_enabled llamacpp && jobs+=(llamacpp)
  jobs+=(profile)

  rc_dir="$(mktemp -d "${TMPDIR:-/tmp}/dotfiles-update.XXXXXX")"
  echo -e "${INFO}herdr ${NORM}running in parallel: ${jobs[*]}"
  for job in "${jobs[@]}"; do
    herdr_start_job "$job" "$rc_dir" || return 1
  done

  # Offer all missing recipe models after the other jobs start, so the picker never
  # delays them. The model choice is made per-run and is not stored in profile.toml;
  # the model workspace fetches exactly the rows selected in the main pane.
  # Exit codes: 0 selected (or nothing missing), 10 declined or
  # unanswered, anything else = the plan pass failed (see the script's header).
  if [[ "$models_ask" == 1 ]] && [[ "${DOTFILES_SKIP_MODELS:-}" != 1 ]] && models_box; then
    echo -e "${INFO}models ${NORM}checking ~/models..."
    bash "$DOT_DIR/bin/llamacpp-fetch-missing" --ask --select-out "$rc_dir/models.select"
    ask_rc=$?
    case "$ask_rc" in
      0) jobs+=(models) ;;
      10) echo -e "  ${WARN}models${NORM} not downloading (no models selected); retry with: bash $DOT_DIR/bin/llamacpp-fetch-missing" ;;
      *) echo -e "  ${WARN}models${NORM} could not check ~/models (rc $ask_rc); not downloading" ;;
    esac
  fi
  if [[ " ${jobs[*]} " == *" models "* ]]; then
    env_prefix="LOS_FETCH_YES=1 "
    # The picker writes exact recipe rows; the workspace must not repeat the choice.
    [[ -s "$rc_dir/models.select" ]] && env_prefix="${env_prefix}LOS_FETCH_SELECT='$rc_dir/models.select' "
    herdr_start_job models "$rc_dir" "$env_prefix" || return 1
  fi

  local pending=("${jobs[@]}") still=() failed=()
  while ((${#pending[@]})); do
    still=()
    for job in "${pending[@]}"; do
      if [[ -f "$rc_dir/$job.rc" ]]; then
        rc=$(<"$rc_dir/$job.rc")
        if [[ "$rc" == 0 ]]; then
          echo -e "${PASS}done ${NORM}$job"
          # A successful models job closes right away, and it is the one job whose output
          # says what actually landed -- print the tail before the pane goes.
          [[ "$job" == models ]] &&
            herdr pane read "$(herdr_job_id "$rc_dir" "$job" pane)" --source recent-unwrapped --lines 6 2>/dev/null | sed 's/^/    /'
          herdr workspace close "$(herdr_job_id "$rc_dir" "$job" ws)" >/dev/null
        else
          echo -e "${FAIL}failed ${NORM}$job (rc $rc), workspace $(herdr_job_id "$rc_dir" "$job" ws) left open:"
          herdr pane read "$(herdr_job_id "$rc_dir" "$job" pane)" --source recent-unwrapped --lines 15 2>/dev/null | sed 's/^/    /'
          echo
          failed+=("$job")
        fi
      elif ! herdr workspace get "$(herdr_job_id "$rc_dir" "$job" ws)" &>/dev/null; then
        echo -e "${FAIL}workspace for $job was closed before it finished${NORM}"
        failed+=("$job")
      else
        still+=("$job")
      fi
    done
    pending=("${still[@]}")
    ((${#pending[@]})) && sleep 3
  done
  rm -rf "$rc_dir"

  if ((${#failed[@]})); then
    echo -e "${FAIL}update finished with failures: ${failed[*]}${NORM}"
    return 1
  fi
  echo -e "${PASS}all parallel jobs done${NORM}"
}

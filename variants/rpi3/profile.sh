#!/usr/bin/env bash
# Minimal shell profile for the Raspberry Pi 3 variant. It REPLACES the shared
# profile on the board (setup.sh skips shared there), so it carries only what
# the board uses: the git aliases, the basic network helpers, dotfiles_update,
# and the AI-tool aliases for the three harnesses the board stows (pi needs no
# alias, its binary is `pi`). No mise, no desktop paths -- see variants/rpi3/setup.sh.

export EDITOR="nvim"
export SUDO_EDITOR="$EDITOR"

DOT_DIR="$HOME/dotfiles"

# The fetch + guard + reset half is shared with the other variants that define
# their own dotfiles_update (variants/shared/_update_sync.sh): it warns about
# local work before 'git reset --hard origin/main' destroys it.
[ -f "$DOT_DIR/variants/shared/_update_sync.sh" ] && . "$DOT_DIR/variants/shared/_update_sync.sh"

# dotfiles_update: git pull + full setup. No stacks wizard here: the board
# answers no optional stacks (no profile.toml is ever written), so --setup has
# nothing extra to run.
dotfiles_update() {
  dotfiles_update_sync || return 1
  "$SHELL" "$DOT_DIR/setup.sh"
}

alias update_dotfiles="dotfiles_update"

gcommits() {
  if [ -z "$1" ]; then
    git log --format="%C(auto)%h (%s, %ad)" -n 20 | cat
  else
    git log --format="%H" -n "$1" | cat
  fi
}

use() {
  printf "\033[0;34m( %s )\033[0m\n" "$1"
}

# alias with command print
_set() {
  alias "$1"="use '$2' && $2"
}

_set ll "ls -al"
_set e "nvim"
_set v "nvim"

# git aliases -- the shell-level companions of the git config aliases
# (install_git_config in utils.sh): git s / git co / ... work everywhere, these
# print the command they run.
_set gba "git branch -a"
_set gaa "git add -A"
_set gd "git diff"
_set gs "git status --short"
_set gco "git checkout"
_set gcp "git cherry-pick"
_set gci "git commit"
_set gcia "git commit --amend --no-edit"
_set grb "git rebase -i"
_set gp "git pull"
_set gpp "git push"
_set gfa "git fetch --all"
_set gfu "git fetch upstream"
_set grh "git reset --hard"
_set rho "git fetch origin && git reset --hard origin/\$(git branch --show-current)"
_set gl "git log --oneline --graph"
_set gpft "git push --follow-tags"

# Power-user dev aliases -- the same names the shared profile uses, so the
# board and the workstations answer to the same chords.
_set lt "eza --tree --level=2 --long --icons --git --git-ignore --ignore-glob='.git'"
_set lg "lazygit"
# Debian ships fd as fdfind; keep the name the other machines use.
command -v fdfind &>/dev/null && _set fd "fdfind"

# AI-tool aliases -- the board stows pi, opencode and herdr (variants/rpi3/setup.sh).
_set oo "opencode"

ai() {
  opencode "$@"
}

# `herdr update` regenerates ~/.config/herdr/config.toml and drops the [keys] table
# from configs/herdr/keys.toml, so re-apply it right after a successful update.
herdr() {
  command herdr "$@"
  local rc=$?
  if [ "$1" = update ] && [ "$rc" -eq 0 ]; then
    "$DOT_DIR/bin/herdr-config" ensure-keys
  fi
  return "$rc"
}

# ---- basic network helpers ---------------------------------------------------

iph() {
  echo "$(hostname).local"
}

ipp() {
  if command -v dig &>/dev/null; then
    dig +short myip.opendns.com @resolver1.opendns.com
  else
    curl -s https://api.ipify.org; echo
  fi
}

ipl() {
  if command -v ip &>/dev/null; then
    ip -4 route get 1.1.1.1 2>/dev/null | grep -oP 'src \K[0-9.]+'
  else
    hostname -I 2>/dev/null | awk '{print $1}' || echo "Unable to determine local IP"
  fi
}

killport() {
  if [ -z "$1" ]; then
    echo "Usage: killport <port_number>"
    return 1
  fi
  lsof -i ":$1" | grep LISTEN | awk '{print $2}' | xargs -r kill -9
}
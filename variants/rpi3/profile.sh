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
# killport / iph / ipp / ipl / herdr come from the shared partial, the same
# copy the workstation profile uses: the board used to carry its own stale ones.
[ -f "$DOT_DIR/variants/shared/_net.sh" ] && . "$DOT_DIR/variants/shared/_net.sh"
# use / _set / gcommits and the common git aliases come from the shared partial
# too: one copy for the board and the workstations.
[ -f "$DOT_DIR/variants/shared/_git_aliases.sh" ] && . "$DOT_DIR/variants/shared/_git_aliases.sh"

# dotfiles_update: git pull + full setup. No stacks wizard here: the board
# answers no optional stacks (no profile.toml is ever written). --setup still
# reaches setup.sh so setup mode turns on and pi-llm-source re-asks which LLM
# box the board uses.
dotfiles_update() {
  dotfiles_update_sync || return 1
  "$SHELL" "$DOT_DIR/setup.sh" "$@"
}

alias update_dotfiles="dotfiles_update"

_set ll "ls -al"
_set e "nvim"
_set v "nvim"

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

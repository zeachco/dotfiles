#!/bin/sh
# dotfiles_update_sync: the fetch + guard + reset half of dotfiles_update, shared
# by every variant that defines its own dotfiles_update (shared, rpi3, termux)
# and by bin/dotfiles-update-cron (the nightly work-agent task).
# The guard was added to the shared profile in b7f7eec ("prevent accidentally
# losing local changes"); rpi3 and termux copied dotfiles_update before that and
# kept resetting --hard over local work without asking. One copy now — the cron
# task had its own copy until 2026-12-16 and the two had already diverged.
#
# Returns 0 when the tree is at origin/main and the caller may continue (run
# setup.sh and whatever else the caller adds).
# Returns 2 when DOTFILES_UPDATE_NONINTERACTIVE is set and the tree has local
# work: the update was skipped and nothing was touched. The cron task exits 0
# on this (a skip is a normal outcome overnight); the interactive callers never
# set the flag.
# Returns 1 on a real error (fetch or reset failed) or an interactive abort.

dotfiles_update_sync() {
  cd "$DOT_DIR" || return 1
  git fetch || return 1

  # git reset --hard below throws away local work, warn before it happens.
  # Check every *tracked* file (staged + unstaged changes vs HEAD). Untracked
  # files are safe — reset --hard never touches them — so they must not gate
  # the update (status --porcelain flagged them and re-prompted forever).
  DIRTY=$(git diff --name-only HEAD)
  UNPUSHED=$(git log --oneline origin/main..HEAD 2>/dev/null)
  if [ -n "$DIRTY" ] || [ -n "$UNPUSHED" ]; then
    printf "\033[0;33mdotfiles has local work that 'git reset --hard origin/main' will destroy:\033[0m\n"
    [ -n "$DIRTY" ] && printf "\nuncommitted changes:\n%s\n" "$DIRTY"
    [ -n "$UNPUSHED" ] && printf "\nunpushed commits:\n%s\n" "$UNPUSHED"
    # The cron task sets the flag: there is nobody to ask, a skip is the answer.
    if [ -n "${DOTFILES_UPDATE_NONINTERACTIVE:-}" ]; then
      printf "\nnon-interactive, skipping the update\n"
      cd - >/dev/null || return 1
      return 2
    fi
    if [ ! -t 0 ]; then
      printf "\nnot a tty, aborting update\n"
      cd - >/dev/null || return 1
      return 1
    fi
    printf "\ndiscard it and reset to origin/main? [y/N] "
    read -r REPLY_RESET
    case "$REPLY_RESET" in
      y | Y | yes | YES) ;;
      *)
        printf "aborted, dotfiles left untouched\n"
        cd - >/dev/null || return 1
        return 1
        ;;
    esac
  fi

  git reset --hard origin/main || { cd - >/dev/null || return 1; return 1; }
  cd - >/dev/null || return 1
}
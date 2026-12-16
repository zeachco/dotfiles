#!/bin/sh
# dotfiles_update_sync: the fetch + guard + reset half of dotfiles_update, shared
# by every variant that defines its own dotfiles_update (shared, rpi3, termux).
# The guard was added to the shared profile in b7f7eec ("prevent accidentally
# losing local changes"); rpi3 and termux copied dotfiles_update before that and
# kept resetting --hard over local work without asking. One copy now.
#
# Returns 0 when the tree is at origin/main and the caller may continue (run
# setup.sh and whatever else the variant adds); 1 when the update was aborted
# and the tree was left untouched.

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
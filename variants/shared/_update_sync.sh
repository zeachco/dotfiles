#!/bin/sh
# The two shared halves of dotfiles_update, used by every variant that defines
# its own dotfiles_update:
#
#   dotfiles_update_sync   the fetch + guard + reset half -- shared by the
#                          shared, rpi3 and termux profiles and by
#                          bin/dotfiles-update-cron (the nightly work-agent
#                          task).
#   dotfiles_update_setup  the setup half: the sync, then the stacks wizard
#                          when the run is a setup run -- shared by the shared
#                          and termux profiles. rpi3 does not use it: the board
#                          answers no optional stacks, so it calls the sync and
#                          runs setup.sh with no wizard.
# The guard was added to the shared profile in b7f7eec ("prevent accidentally
# losing local changes"); rpi3 and termux copied dotfiles_update before that and
# kept resetting --hard over local work without asking. One copy now — the cron
# task had its own copy until 2026-12-16 and the two had already diverged.
#
# dotfiles_update_sync returns 0 when the tree is at origin/main and the caller
# may continue (run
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

# dotfiles_update_setup: the setup half of dotfiles_update -- the sync, then,
# when the run is a setup run, the stacks wizard. A run is a setup run when
# --setup is anywhere in the arguments, or when profile.toml is missing (a
# first run has no stacks answer yet). The wizard rewrites profile.toml; setup
# mode then sets DOTFILES_SETUP=1, which makes the setup-mode questions ask
# again (bin/pi-llm-source re-asks which box serves the models; an ordinary
# ./setup.sh or dotfiles_update on a configured box does not).
# ./setup.sh --setup does the same as dotfiles_update --setup.
#
# Returns the sync's status when the sync failed, 1 when the wizard failed,
# 0 otherwise.
dotfiles_update_setup() {
  # No `local`: this partial is POSIX sh (the same style as the sync's
  # DIRTY/UNPUSHED above), and every sourcing shell (bash, zsh) allows it.
  dotfiles_stack_setup=""
  case " $* " in *" --setup "*) dotfiles_stack_setup=1 ;; esac
  [ -f "$DOT_DIR/profile.toml" ] || dotfiles_stack_setup=1
  dotfiles_update_sync || return 1

  if [ -n "$dotfiles_stack_setup" ]; then
    ( cd "$DOT_DIR" && bin/dotfiles-stack setup ) || return 1
    DOTFILES_SETUP=1
    export DOTFILES_SETUP
  fi
}

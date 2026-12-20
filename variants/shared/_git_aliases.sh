# shellcheck shell=bash
# Shell alias helpers shared by the three profiles that carry them: shared,
# termux and rpi3 (rpi3 replaces the shared profile on the board). Each used to
# carry its own copy of use / _set / gcommits and the common git aliases, and
# the copies had already drifted: termux's _set left the alias name unquoted,
# two gcommits copies passed $1 unquoted to git log, and the alias lists had
# small per-profile gaps. One definition now -- keep it here, not in a profile.
#
# The aliases below are the ones all three profiles carried. Variant extras
# (gpaa, rhu, pr, lt, termux-*, ...) stay in their own profile.

use() {
  printf "\033[0;34m( %s )\033[0m\n" "$1"
}

# alias with command print
_set() {
  # The alias body must carry the concrete command, so $2 expands now.
  # shellcheck disable=SC2139
  alias "$1"="use '$2' && $2"
}

gcommits() {
  if [ -z "${1:-}" ]; then
    git log --format="%C(auto)%h (%s, %ad)" -n 20 | cat
  else
    git log --format="%H" -n "$1" | cat
  fi
}

# git aliases -- the shell-level companions of the git config aliases
# (install_git_config in utils.sh): git s / git co / ... work everywhere,
# these print the command they run.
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
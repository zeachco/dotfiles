#!/usr/bin/env bash

# When xcode needs to be reinstalled or is corrupted
xcode_reinstall() {
  # xcode-select -print-path feeds a root rm -rf, so only remove a path that really
  # is a developer-dir location. Anything else (empty, relative, a stray root) is
  # refused instead of deleted.
  local p
  p="$(xcode-select -print-path 2>/dev/null)"
  case "$p" in
    /Library/Developer/* | /Applications/Xcode*.app/Contents/Developer) ;;
    *) echo "xcode-select returned an unexpected path: '$p' -- refusing to remove it" >&2; return 1 ;;
  esac
  sudo rm -rf "$p"
  xcode-select --install
}

dark() {
  enabled=${1:-true}
  osascript -e "tell application \"System Events\" to tell appearance preferences to set dark mode to $enabled"
}

# In conjunction with the shared install that uses brew on osx
source "$(brew --prefix)/opt/zsh-vi-mode/share/zsh-vi-mode/zsh-vi-mode.plugin.zsh"

docker() {
  # Use local variable to avoid scope issues in subshells
  local docker_bin
  docker_bin="$(which docker 2>/dev/null || echo "${HOMEBREW_PREFIX:-/usr/local}/bin/docker")"

  # Ensure docker is installed
  which docker >/dev/null || brew install docker

  # Ensure colima is installed
  which colima >/dev/null || { brew install colima && sleep 1; }

  # Start colima if docker daemon isn't responding
  $docker_bin version >/dev/null 2>&1 || {
    colima start && sleep 1
    DOCKER_HOST=$(colima status -j 2>/dev/null | jq -r '.docker_socket')
    export DOCKER_HOST
  }

  $docker_bin "$@"
}

# --- llama.cpp router (launchd agent com.zeachco.llama-router) --------------------
# The router's environment lives in its plist's EnvironmentVariables, so nothing needs
# re-applying here on each shell start.
#
# The control layer is the los binary (llamacpp/los, specs/los.md): `los` (TUI),
# `los status`, `los models`, `los load/unload/drain`, `los restart`, `los tts`.
# These are the macOS-only leftovers with no binary equivalent; the los-* verbs
# that used to live in llamacpp/shared/_llama.sh are gone with it.
LOS_LABEL="com.zeachco.llama-router"
LOS_LOG="$HOME/Library/Logs/llama-router/router.log"

_los_target() { echo "gui/$(id -u)/$LOS_LABEL"; }

# stdout and stderr share one file on purpose: a failed model load interleaves banners
# (stdout) with the actual error (stderr), and split files lose the ordering.
los-logs() { tail -n "${1:-80}" -f "$LOS_LOG"; }

# The Metal wired limit is the binding constraint on how many models fit. It resets to
# 0 on every reboot, which is why com.zeachco.iogpu-limit exists to re-apply it.
los-mem() {
  echo "iogpu.wired_limit_mb = $(sysctl -n iogpu.wired_limit_mb)  (0 = default, ~36 GiB of 48)"
  sysctl vm.swapusage
  ps -Ao pid,ppid,rss,%cpu,comm | grep -E 'llama' | grep -v grep
}

# --- vLLM (launchd agent com.zeachco.vllm) ----------------------------------------
# One model for each server process: `vllm-ctl use <id>` starts it, `vllm-ctl stop`
# gives the memory back. It runs beside the llama.cpp router. See vllm/README.md.
# shellcheck disable=SC2139  # aliases expand at definition, as intended
alias vllm-ctl="$HOME/dotfiles/vllm/osx/vllm-ctl"

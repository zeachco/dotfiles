#!/usr/bin/env bash
# shellcheck source=utils.sh
. ~/dotfiles/utils.sh

echo "Will install using $SHELL ($0)"

# Materialize vendored git submodules. vendor/mattpocock-skills feeds the opencode
# skills config; `git reset --hard` in the update path does not refresh submodules,
# so this keeps them present on a fresh box and after an update.
git -C "$DOT_DIR" submodule update --init --recursive

# run the correct setup file
# Detection lives in one place for the whole repo: dotfiles_variant (utils.sh)
# prints the variant name (osx | nixos | archlinux | rpi3 | termux), or nothing
# for a Linux with no OS-specific profile. herdr_fan_out and bin/dotfiles-job
# call the same function, so all three paths agree on this box.
unameOut="$(uname -s)"
case "${unameOut}" in
Linux*|Darwin*) ;;
*) echo "No setup for this OS (${unameOut})" ;;
esac
variant="$(dotfiles_variant)"

# --setup: same as `dotfiles_update --setup` without the git reset. Re-run the stacks
# wizard (it rewrites profile.toml) and switch on setup mode, so the missing-model
# offer happens. A missing profile.toml gets the same treatment further down.
# The rpi3 minimal variant has no stacks to pick, so it only switches setup mode on
# (bin/pi-llm-source re-asks which box the board uses).
case " $* " in
*" --setup "*)
  if [[ "$variant" != rpi3 ]]; then
    bash "$DOT_DIR/bin/dotfiles-stack" setup || exit 1
  fi
  DOTFILES_SETUP=1
  export DOTFILES_SETUP
  ;;
esac

# Inside Herdr the long steps (system update, llama.cpp rebuild, profile install)
# run in parallel workspaces; this thread only waits on them. See herdr_fan_out.
if herdr_fan_out_available; then
  herdr_fan_out
  exit $?
fi

# Model-offer gate: ask about missing GGUF models only in setup mode —
# explicit `dotfiles_update --setup` (DOTFILES_SETUP=1),
# or the first run, when profile.toml does not exist yet. Captured here on
# purpose: the stacks wizard below writes profile.toml, and a box that
# already answered must not be asked again on an ordinary ./setup.sh.
models_ask=0
[[ -n "${DOTFILES_SETUP:-}" || ! -f "$DOT_DIR/profile.toml" ]] && models_ask=1

# rpi3 is the deliberate minimum for the 1 GB board: its variant carries the git
# config, the pi config and its own shell profile, so the shared stack is skipped
# there instead of layered on top -- with it go the stacks wizard (no stack fits
# a board), the full package set, kokoro TTS, the llama.cpp clone, the desktop
# stows and the Framework daemon. Every other box keeps the shared profile.
minimal_variant=0
[[ "$variant" == rpi3 ]] && minimal_variant=1

if [[ "$minimal_variant" == 1 ]]; then
  echo -e "${WARN}rpi3: minimal variant -- shared profile skipped${NORM}"
else
  install_profile "shared"

  # Ask which optional stacks this box wants (bin/dotfiles-stack, fzf) when this is
  # the first interactive run -- profile.toml is then written and every install step
  # below checks the answer. Silent when profile.toml exists, when there is no
  # terminal, or when fzf is missing. fzf itself arrived with the shared profile.
  stack_ask_if_missing
fi

# Which llama.cpp server do pi and opencode use on this box: the machine itself, or
# another one on the LAN? Asked once, in this visible pane, and remembered in
# ~/.pi/agent/llm-source.conf (bin/pi-llm-source). The answer is applied after the
# variant below, so a remote pick wins over the variant's own default model.
bash "$DOT_DIR/bin/pi-llm-source" ask-if-missing

# An OS profile only runs when one exists for the detected environment; on any
# other Linux the shared profile is the whole setup (the old debian/ubuntu
# variants were dropped -- their tools moved to mise).
if [[ -n "$variant" ]]; then
  install_profile "$variant"
else
  echo -e "${WARN}no OS-specific profile; shared profile only${NORM}"
fi

# The Framework Desktop keyboard-LED ring is an addon of the los daemon now
# (llamacpp/los/addons/framework-rgb, issue #5): its build, the root helper
# install and the retirement of the old framework-rgb@<user> system daemon all
# live in llamacpp/los/setup.sh, which the llama.cpp stack runs on the
# local-model boxes. There is no separate root daemon to install here.

# Omarchy is an Arch overlay with setup-only configuration (no shell profile).
# Apply it after the Arch profile so Hyprland overrides, including the numpad
# workspace bindings, are stowed after the base OS configuration.
if [[ "$variant" == archlinux ]] && command -v omarchy &>/dev/null; then
  echo -e "${INFO}applying ${NORM}omarchy configuration..."
  "$SHELL" "$DOT_DIR/variants/omarchy/setup.sh"
fi

# Apply the remembered llama.cpp choice (bin/pi-llm-source): rewrite pi's and
# opencode's provider URLs and model lists after every stow and every variant default,
# so the answer wins. A box with no answer keeps its legacy per-variant config.
bash "$DOT_DIR/bin/pi-llm-source" apply

# Offer missing GGUF models on a local-LLM box, but only in setup mode (see
# models_ask above). Inside Herdr, the main pane makes the choice instead.
if [[ "$models_ask" == 1 ]] && [[ -z "${DOTFILES_JOB:-}" ]] && [[ -z "${DOTFILES_SKIP_MODELS:-}" ]] && models_box; then
  bash "$DOT_DIR/bin/llamacpp-fetch-missing"
fi

# Prune stale profiles/hooks only now, so aliases stay available during the update.
clean_imports

echo "All done!"

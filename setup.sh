#!/usr/bin/env bash
. ~/dotfiles/utils.sh

echo "Will install using $SHELL ($0)"

# Inside Herdr the long steps (system update, llama.cpp rebuild, profile install)
# run in parallel workspaces; this thread only waits on them. See herdr_fan_out.
if herdr_fan_out_available; then
  herdr_fan_out
  exit $?
fi

# run the correct setup file
unameOut="$(uname -s)"
case "${unameOut}" in
Linux*)
  # NixOS first: it has no pacman/apt, and /etc/NixOS is the distro's own marker.
  if [[ -f /etc/NixOS ]] || grep -q '^ID=nixos' /etc/os-release 2>/dev/null; then
    OS_DIR=variants/nixos
  # Then Arch Linux
  elif [[ -f /etc/arch-release ]] || command -v pacman &>/dev/null; then
    OS_DIR=variants/archlinux
  else
    # Other Linux (Ubuntu, Fedora, …): the shared profile alone, no OS variant.
    OS_DIR=""
  fi
  ;;
Darwin*) OS_DIR=variants/osx ;;
*) echo "No setup for this OS (${unameOut})" ;;
esac

# Check for Termux environment
if [[ -n "$TERMUX_VERSION" ]] || [[ "$PREFIX" == *"com.termux"* ]]; then
  OS_DIR=variants/termux
fi

install_profile "shared"

# Ask which optional stacks this box wants (bin/dotfiles-stack, fzf) when this is
# the first interactive run -- profile.toml is then written and every install step
# below checks the answer. Silent when profile.toml exists, when there is no
# terminal, or when fzf is missing. fzf itself arrived with the shared profile.
stack_ask_if_missing

# An OS profile only runs when one exists for the detected environment; on any
# other Linux the shared profile is the whole setup (the old debian/ubuntu
# variants were dropped -- their tools moved to mise).
if [[ -n "$OS_DIR" ]]; then
  # Extract just the variant name from the OS_DIR path
  install_profile "$(basename "$OS_DIR")"
else
  echo -e "${WARN}no OS-specific profile; shared profile only${NORM}"
fi

# Install the Framework Desktop RGB monitor as the privileged
# framework-rgb@<user> system daemon. Not on NixOS: ryzen / Framework utilities
# are intentionally not installed there.
if [[ "$unameOut" == Linux* ]] && ! is_nixos; then
  "$SHELL" "$DOT_DIR/framework-ryzen/setup.sh"
fi

# Omarchy is an Arch overlay with setup-only configuration (no shell profile).
# Apply it after the Arch profile so Hyprland overrides, including the numpad
# workspace bindings, are stowed after the base OS configuration.
if [[ "$(basename "$OS_DIR")" == "archlinux" ]] && command -v omarchy &>/dev/null; then
  echo -e "${INFO}applying ${NORM}omarchy configuration..."
  "$SHELL" "$DOT_DIR/variants/omarchy/setup.sh"
fi

# Local models: fetch the GGUF set this box named in profile.toml, without a prompt.
# With an empty set, bin/llamacpp-fetch-missing falls back to its own first-install
# picker or [y/N], and declines quietly (exit 0) when there is no terminal. Inside a
# fan-out job the `models` job does this instead, so DOTFILES_JOB skips it here.
if [[ -z "${DOTFILES_JOB:-}" ]] && [[ -z "${DOTFILES_SKIP_MODELS:-}" ]] && models_box && stack_enabled models; then
  bash "$DOT_DIR/bin/llamacpp-fetch-missing"
fi

# Prune stale profiles/hooks only now, so aliases stay available during the update.
clean_imports

echo "All done!"

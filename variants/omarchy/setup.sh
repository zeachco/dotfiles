#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

# Linux metrics collector for the system graphs in the Omarchy bar.
install_pkg dropbox

# Omarchy look and feel configs
stow_link hypr
stow_link omarchy
stow_link wireplumber
stow_link alacritty
stow_link alacritty-omarchy
stow_link foot
stow_link nvim

# Drop saved workspace selections for the retired Lua layout. Omarchy will use
# its built-in layout cycle and defaults for those workspaces from now on.
LAYOUTS_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/omarchy/workspace-layouts"
for layout_file in "$LAYOUTS_DIR"/*.lua; do
  [[ -f $layout_file ]] || continue
  if grep -qF 'lua:custom-3-cols' "$layout_file"; then
    rm -f -- "$layout_file"
  fi
done

# Plasma Bigscreen (profile.toml stack `bigscreen`, see bin/dotfiles-stack): its
# package does not pull in Qt's Wayland platform plugin, which it needs when
# started from a virtual console.
if stack_enabled bigscreen; then
  install_pkg plasma-bigscreen
  install_pkg qt6-wayland
fi

install s-tui  # cli tool for CPU benchmarks

# JetBrains Mono Nerd Font (alacritty terminal font)
if ! pacman -Qq ttf-jetbrains-mono-nerd &>/dev/null; then
  echo -e "${WARN}installing ${NORM}ttf-jetbrains-mono-nerd..."
  sudo pacman -S ttf-jetbrains-mono-nerd --needed --noconfirm
fi

# Offline text-to-speech (speak to the default output via espeak-ng "text")
install espeak-ng

# Disable the optional screensaver everywhere.
omarchy-toggle screensaver-off on

# The Strix Halo desktop also skips the idle lock entirely: it sits at a desk
# running long local-model jobs, and a 300s lock interrupts watching them. Same
# CPU gate as llamacpp/archlinux/update.sh -- the laptops keep locking. Both
# toggles are marker files under ~/.local/state/omarchy that the commands rm -f
# on change, so they are set here rather than stowed. Undo on the box itself
# with `omarchy toggle idle allow-idle`.
if grep -qi "ryzen ai max" /proc/cpuinfo 2>/dev/null; then
  omarchy-toggle-idle stay-awake >/dev/null
fi

# Phone as webcam / second screen (see bin/phone; profile.toml stack `phone`).
# Bootstrap only when the virtual camera module is missing: `phone setup` opens a
# pkexec dialog, and there is nothing to do once the packages are in place, so
# routine setup runs stay silent.
if stack_enabled phone && command -v hyprctl &>/dev/null && ! pacman -Qq v4l2loopback-dkms &>/dev/null; then
  echo -e "${INFO}bootstrapping ${NORM}phone webcam/second-screen support..."
  "$DOT_DIR/bin/phone" setup
fi

# Philips Hue CLI (profile.toml stack `hue`, see bin/dotfiles-stack): the
# official release binary at /usr/local/bin/openhue (bin/hue-install), plus
# the pairing offer when a terminal is present. The bar widget
# (plugins/olivier.hue) hides itself until openhue is paired, so an unpaired
# box sees no change.
if stack_enabled hue; then
  bash "$DOT_DIR/bin/hue-install"
fi

# Apply and validate Hyprland configuration when setup runs in a live session.
if command -v hyprctl &>/dev/null && [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
  echo -e "${INFO}reloading ${NORM}Hyprland configuration..."
  if hyprctl reload; then
    hyprctl configerrors
  else
    echo -e "${WARN}Hyprland reload failed; the configuration will apply on next login.${NORM}"
  fi
fi

echo -e "${PASS}Omarchy setup complete!${NORM}"

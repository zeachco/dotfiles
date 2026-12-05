#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

# NixOS splits in two: user-level packages go through `nix profile` (so the
# shared `install`/`install_pkg` calls work unchanged), while anything that
# needs root -- login shell, fonts, system services, Vulkan -- is declarative in
# variants/nixos/dotfiles.nix, imported from /etc/nixos/configuration.nix.

# `nix profile` is a flakes/nix-command feature; enable it per user so the
# shared profile can install into the profile without touching /etc/nix.
NIX_CONF="$HOME/.config/nix/nix.conf"
# Require BOTH features; a bare `experimental-features = nix-command` line would
# otherwise pass and shadow the system-level flakes setting for raw `nix` calls.
if ! grep -qs 'experimental-features.*nix-command' "$NIX_CONF" ||
   ! grep -qs 'experimental-features.*flakes' "$NIX_CONF"; then
  echo -e "${WARN}enabling ${NORM}nix-command + flakes in $NIX_CONF"
  mkdir -p "$(dirname "$NIX_CONF")"
  echo "experimental-features = nix-command flakes" >>"$NIX_CONF"
else
  print_exists "nix-command + flakes"
fi

# Expose the module to the system config. /etc/nixos is root-owned, so the
# link is made once with sudo and the import is left to the user: rewriting
# configuration.nix from a dotfiles script is the one thing nobody wants.
MODULE_LINK=/etc/nixos/dotfiles.nix
if [[ -L "$MODULE_LINK" && "$(readlink "$MODULE_LINK")" == "$DOT_DIR/variants/nixos/dotfiles.nix" ]]; then
  print_exists "$MODULE_LINK"
elif [[ -d /etc/nixos ]]; then
  echo -e "${WARN}linking ${NORM}$MODULE_LINK -> variants/nixos/dotfiles.nix"
  sudo ln -sfn "$DOT_DIR/variants/nixos/dotfiles.nix" "$MODULE_LINK"
fi
if ! grep -qs 'dotfiles.nix' /etc/nixos/configuration.nix; then
  echo -e "${WARN}add ${NORM}./dotfiles.nix to the imports of /etc/nixos/configuration.nix, then: sudo nixos-rebuild switch"
fi

# User-level tools. Package parity with the archlinux variant
# (variants/archlinux/setup.sh), installed into the user's `nix profile`, minus
# what has no nixpkgs equivalent and minus the ryzen / llama.cpp utilities,
# which are intentionally NOT installed on NixOS:
#   * `yay` (AUR helper) -- NixOS has no AUR
#   * `vlc-plugin-*` (Arch splits VLC plugins) -- nixpkgs `vlc` bundles them
#   * llama.cpp Vulkan build deps + router + models + ryzen/Strix-Halo setup
#   * `pi_set_default_model llamacpp-auto` (no local llama.cpp router here)
# nixpkgs attribute names differ from pacman names; `install <cmd> <pkg>` passes
# <pkg> straight to `nixpkgs#<pkg>`, so give the nixpkgs attribute. System-level
# state (login shell, fonts, pipewire, avahi, flatpak portal) is declarative in
# variants/nixos/dotfiles.nix; only the CLI tool itself is installed here.
install unzip
install curl
install gcc
# NixOS ships no python3, unlike Arch and macOS. bin/llamacpp-sync, the herdr
# los-status plugin and repos' project scripts all use `#!/usr/bin/env python3`.
install python3
install make gnumake # nixpkgs attribute is gnumake
install cmake
install zsh
install s-tui # cli tool for CPU benchmarks
install nvtop nvtopPackages.full # nixpkgs splits nvtop per GPU; `full` ships every backend
install btop
install flatpak
install fd
install fzf
install bat
install starship
install bw bitwarden-cli # nixpkgs attribute is bitwarden-cli; binary is `bw`
install avahi-browse avahi # mDNS (Chromecast discovery); service in dotfiles.nix
install cvlc vlc # nixpkgs `vlc` ships cvlc; no separate vlc-cli
install alacritty
install opencode # `oo`/`ai` in the shared profile; shared setup leaves it to mise,
                 # which NixOS does not use for it

# Check neovim version and install/update if needed
neovimVersion=$(nvim --version 2>/dev/null | head -n 1 | awk '{print $2}' || echo "0.0.0")
if [ "$(echo "${neovimVersion} v0.8" | tr " " "\n" | sort -V | tail -n 1)" = "${neovimVersion}" ]; then
  print_exists "neovim $neovimVersion"
else
  print_needs "neovim 0.8+"
  install nvim neovim
fi

# Install VictorMono Nerd Font (same as archlinux; ~/.local/share/fonts needs
# no nixos-rebuild, unlike fonts.packages in dotfiles.nix).
FONT=VictorMono
FONT_FILE="$HOME/.local/share/fonts/$FONT/$FONT Nerd Font Complete.ttf"
if [ -f "$FONT_FILE" ] || { command -v fc-list &>/dev/null && fc-list | grep -qi victormono; }; then
  print_exists "VictorMono Font"
else
  print_needs "VictorMono Font"
  mkdir -p ~/.local/share/fonts/$FONT
  curl -fLo "$FONT_FILE" "https://github.com/ryanoasis/nerd-fonts/raw/HEAD/patched-fonts/$FONT/${FONT}NerdFont-Regular.ttf"
  if command -v fc-cache &>/dev/null; then fc-cache -f -v; fi
fi

stow_link wireplumber
stow_link alacritty
stow_link alacritty-archlinux # same plain-shell os.toml as on Arch
stow_link nvim
unfold_dir "$HOME/.config/opencode/skills"
stow_link opencode

# Herdr: make new interactive pane shells login shells so ~/.profile is read
# (option A; `terminal.shell_mode` = login in herdr's config reference). Patch
# in place -- herdr-config never retemplates; `herdr update` regenerates the
# live config.toml wholesale, so re-apply every setup. Seeded copy lives in
# configs/herdr/config.seed.toml. Validate with `herdr config check`.
if command -v herdr &>/dev/null; then
  "$DOT_DIR/bin/herdr-config" set terminal shell_mode '"login"'
fi

echo -e "${PASS}NixOS setup complete!${NORM}"

#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

# tools
install unzip
install curl
install gcc
install make
install cmake # llama.cpp configure/build
install zsh
install s-tui # cli tool for CPU benchmarks
install nvtop # per-process GPU/VRAM usage (supports AMDGPU)
# llama.cpp Vulkan backend BUILD deps (the driver alone is not enough). Declared here
# so they cannot silently drift: vulkan-headers was removed by hand on 2026-08-25 and
# every llama.cpp rebuild failed for two weeks without anyone seeing why.
# install_pkg, not install: neither ships a binary of its own name (shaderc provides
# glslc), so the command-based check re-ran pacman on every dotfiles_update.
install_pkg vulkan-headers
install_pkg spirv-headers
install_pkg shaderc # glslc

# Check neovim version and install/update if needed
neovimVersion=$(nvim --version 2>/dev/null | head -n 1 | awk '{print $2}' || echo "0.0.0")

if [ "$(echo "${neovimVersion} v0.8" | tr " " "\n" | sort -V | tail -n 1)" = "${neovimVersion}" ]; then
  print_exists "neovim $neovimVersion"
else
  print_needs "neovim 0.8+"
  install neovim
fi

# Install VictorMono Nerd Font
FONT=VictorMono
if [ -d "$HOME/.local/share/fonts/$FONT" ]; then
  print_exists "VictorMono Font"
else
  print_needs "VictorMono Font"
  mkdir -p ~/.local/share/fonts/$FONT
  cd ~/.local/share/fonts/$FONT || exit 1
  curl -fLo "$FONT Nerd Font Complete.ttf" "https://github.com/ryanoasis/nerd-fonts/raw/HEAD/patched-fonts/$FONT/${FONT}NerdFont-Regular.ttf"
  fc-cache -f -v
fi

# System update (utils.sh). Skipped when the `sysupdate` job already runs it in a
# parallel Herdr workspace (bin/dotfiles-job).
if [[ -z "${DOTFILES_SKIP_SYSUPDATE:-}" ]]; then
  system_update
fi

# Install yay (AUR helper) if not present
if ! command -v yay &>/dev/null; then
  echo -e "${WARN}installing yay (AUR helper)...${NORM}"
  sudo pacman -S --needed git base-devel --noconfirm
  # Build in a private directory: /tmp/yay is a predictable path in a
  # world-writable dir, so a pre-created dir or symlink there would be built
  # and installed with sudo.
  yay_tmp=$(mktemp -d) || exit 1
  git clone https://aur.archlinux.org/yay.git "$yay_tmp/yay"
  (cd "$yay_tmp/yay" && makepkg -si --noconfirm)
  rm -rf "$yay_tmp"
fi

install flatpak
install fd
install fzf
install bat
install starship

install avahi-browse avahi
install cvlc vlc-cli

# VLC 3 is split into optional plugins on Arch. Chromecast output needs these
# plugins for device support, media decoding, and H.264 transcoding.
for package in vlc-plugin-chromecast vlc-plugin-ffmpeg vlc-plugin-x264; do
  install_pkg "$package"
done

# Configure WirePlumber - Sound Blaster GS5 analog stereo profile
# Prevents pro-audio mode from stealing the sound device between apps
stow_link wireplumber
stow_link alacritty
stow_link alacritty-archlinux
stow_link nvim
unfold_dir "$HOME/.config/opencode/skills"
stow_link opencode

# pi opens on the `auto` alias (llama-autorouter.service, :7080): one endpoint that
# resolves to whichever model the box can serve now, so the session never pins a
# model the router may have evicted. The pick is only re-asserted here so a re-run
# restores it after a checkout; both keys are git-stripped (filter.pi-settings)
# because they are machine state.
pi_set_default_model llamacpp-auto auto

# All llama.cpp setup (router install, model fetch check) lives in llamacpp/.
# Skipped when the `llamacpp` job runs it in a parallel Herdr workspace, and when
# the profile.toml stack says this box does not want it (bin/dotfiles-stack).
if [[ -z "${DOTFILES_SKIP_LLAMACPP:-}" ]] && stack_enabled llamacpp; then
  bash "$DOT_DIR/llamacpp/archlinux/setup.sh"
fi

echo -e "${PASS}Arch Linux setup complete!${NORM}"

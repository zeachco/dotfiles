#!/usr/bin/env bash
source "$HOME/dotfiles/utils.sh"

if needs brew; then
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
  # Dynamically find brew - it can be in different locations (Apple Silicon vs Intel)
  if [[ -x /opt/homebrew/bin/brew ]]; then
    eval "$(/opt/homebrew/bin/brew shellenv)"
  elif [[ -x /usr/local/bin/brew ]]; then
    eval "$(/usr/local/bin/brew shellenv)"
  else
    # Unusual install location (custom prefix): brew is on PATH, so ask brew
    # itself. The old `which brew shellenv` passed two names to which and
    # eval'd the binary's path, not its shellenv output.
    if command -v brew >/dev/null 2>&1; then
      eval "$(brew shellenv)"
    fi
  fi
fi

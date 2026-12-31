#!/usr/bin/env bash
# Clone llama.cpp; platform setup handles builds/services. Models come from los.
# Run with bash explicitly, including when the user's login shell is zsh.
#
# No memory gate: any box clones, so small models (classifiers and the like) run
# on modest hardware. los warns about model size instead -- its huggingface addon
# fits each model against the live memory budget, and the TUI shows a
# fits/does-NOT-fit verdict.

clone_llama_cpp() {
  local target="$HOME/dev/llama.cpp"

  if [[ -e "$target" || -L "$target" ]]; then
    echo "llama.cpp: found $target; skipping clone"
  else
    echo "llama.cpp: cloning into $target"
    mkdir -p "$HOME/dev" || return 1
    git clone https://github.com/ggml-org/llama.cpp.git "$target" || return 1
  fi

  # No unattended downloads: models are fetched from los's huggingface addon
  # (type a few characters in the TUI's model filter to search HuggingFace and
  # pick a model; the download writes its preset section and reloads the router).
  echo "llama.cpp: download models from los (the TUI model filter searches HuggingFace)"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  clone_llama_cpp
fi
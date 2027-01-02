#!/usr/bin/env bash
#
# Build and install the phone's local llama.cpp stack (llamacpp/termux/):
#
#   ~/llama.cpp            the source build (CPU-only; PowerVR Vulkan is slow
#                          and unstable, so no Vulkan). Built from source when
#                          missing, because upstream releases are glibc-only.
#   ~/.local/bin/los       the los daemon, built from ../los with cargo.
#   ~/.local/bin/llamacpp-termux
#                          start/stop/status the pair (router :7070, los :7080).
#   ~/models/llama         the served models directory (empty to start).
#
# Gated by shared/_hw-gate.sh: on any non-Termux host this skips with a
# message. Invoke with a literal `bash`, not "$SHELL".
#
# The phone's los serves its own small models on :7080; the variant setup
# (variants/termux/setup.sh) keeps pi and opencode on the LAN box instead.
# To federate instead, add the LAN box: los remote add http://<box>:7080.

set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"
# shellcheck source=../shared/_hw-gate.sh
. "$SCRIPT_DIR/../shared/_hw-gate.sh"

if ! is_termux; then
  echo "llamacpp/termux: not Termux -- skipping (see llamacpp/archlinux or llamacpp/osx)"
  exit 0
fi

say() { echo -e "\033[0;34m== \033[0m$*"; }

# --- 1. llama.cpp (source build, CPU-only) -----------------------------------
LLAMA_DIR="${LLAMA_DIR:-$HOME/llama.cpp}"
LLAMA_SERVER="$LLAMA_DIR/build/bin/llama-server"

if [ -x "$LLAMA_SERVER" ]; then
  say "llama.cpp: already built at $LLAMA_SERVER"
else
  say "llama.cpp: building from source (this takes a while on a phone)..."
  command -v cmake >/dev/null || { echo "llamacpp/termux: cmake missing (pkg install cmake)"; exit 1; }
  [ -d "$LLAMA_DIR/.git" ] || git clone --depth 1 https://github.com/ggml-org/llama.cpp "$LLAMA_DIR"
  # LLAMA_SUBPROCESS=ON enables router mode (one child process per model).
  # SUBPROCESS_SPAWN_VIA_FORK=1: the vendored spawn helper assumes
  # posix_spawn_file_actions_addchdir_np exists unless it sees glibc or macOS;
  # Android/Bionic has neither, so force the portable fork()+exec() path.
  cmake -S "$LLAMA_DIR" -B "$LLAMA_DIR/build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DLLAMA_CURL=ON \
    -DGGML_NATIVE=ON \
    -DLLAMA_SUBPROCESS=ON \
    -DCMAKE_CXX_FLAGS="-DSUBPROCESS_SPAWN_VIA_FORK=1" \
    -DLLAMA_BUILD_TESTS=OFF \
    || { echo "llamacpp/termux: cmake configure failed"; exit 1; }
  cmake --build "$LLAMA_DIR/build" --config Release -j4 \
    || { echo "llamacpp/termux: build failed"; exit 1; }
fi

# --- 2. los daemon ------------------------------------------------------------
say "los: building..."
LOS_SRC="$SCRIPT_DIR/../los"
CARGO_BIN="$(command -v cargo 2>/dev/null || true)"
[ -n "$CARGO_BIN" ] || { echo "llamacpp/termux: cargo missing (pkg install rust)"; exit 1; }
( cd "$LOS_SRC" && "$CARGO_BIN" build --release ) \
  || { echo "llamacpp/termux: los build failed"; exit 1; }

mkdir -p "$HOME/.local/bin"
install -m 755 "$LOS_SRC/target/release/los" "$HOME/.local/bin/los"
say "los: installed at ~/.local/bin/los"

# --- 3. launcher + models dir --------------------------------------------------
install -m 755 "$SCRIPT_DIR/llamacpp-termux" "$HOME/.local/bin/llamacpp-termux"
mkdir -p "$HOME/models/llama"
say "launcher: ~/.local/bin/llamacpp-termux (start|stop|status|restart)"
say "models:   ~/models/llama (drop GGUF files here, or use los load)"

# --- 4. first start ------------------------------------------------------------
say "starting the stack..."
"$HOME/.local/bin/llamacpp-termux" start

echo
echo "Next steps:"
echo "  * load a small model:  los load <file.gguf>   (0.5B-4B at Q4 is the range)"
echo "  * chat through auto:   curl http://127.0.0.1:7080/v1/chat/completions ..."
echo "  * federate with the LAN box:  los remote add http://<box>:7080"
echo "  * keep it at boot:     add 'llamacpp-termux start' to a termux-boot service"
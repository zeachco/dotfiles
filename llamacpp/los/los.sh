#!/bin/sh
# TEMPLATE -- installed to ~/.local/bin/los by setup.sh in this directory; the
# compiled binary goes beside it as los.bin.
#
# The los entry point. When the source tree is there, it runs the binary BUILT
# FROM SOURCE -- rebuilding it first when the sources changed (the same thing
# `rr` does, from the crate's directory). A `los` run after an edit therefore
# always runs the edit, and the daemon unit picks the new binary up on its next
# restart (the TUI offers ^u for that). Without a source tree (or without a
# cargo that can build one), the compiled binary beside this script runs.
#
# Knobs:
#   LOS_SRC           the source directory (default: $DOT_DIR/llamacpp/los)
#   LOS_NO_REBUILD=1  skip the freshness check, run what is there
set -u

SRC="${LOS_SRC:-${DOT_DIR:-$HOME/dotfiles}/llamacpp/los}"
SELF_DIR="$(dirname "$0")"

# cargo: on PATH, or one of the usual installs -- a systemd/launchd unit gets a
# minimal PATH, and the daemon must still be able to rebuild itself.
find_cargo() {
    command -v cargo 2>/dev/null && return 0
    for c in "$HOME/.cargo/bin/cargo" "$HOME/.local/share/mise/shims/cargo" /opt/homebrew/bin/cargo /usr/local/bin/cargo; do
        [ -x "$c" ] && { printf '%s' "$c"; return 0; }
    done
    return 1
}

if [ -z "${LOS_NO_REBUILD:-}" ] && [ -d "$SRC/src" ]; then
    BIN="$SRC/target/release/los"
    # Anything that feeds a rebuild and is newer than the binary: the sources,
    # the manifest, the build script, the lockfile. find's -newer is the
    # portable comparison (test -nt is not POSIX).
    NEWEST=""
    if [ ! -x "$BIN" ] || [ -n "$(find "$SRC/src" -newer "$BIN" -print -quit 2>/dev/null)" ]; then
        NEWEST=1
    else
        for f in "$SRC/Cargo.toml" "$SRC/Cargo.lock" "$SRC/build.rs"; do
            [ -f "$f" ] || continue
            [ -n "$(find "$f" -newer "$BIN" -print -quit 2>/dev/null)" ] && NEWEST=1
        done
    fi
    if [ -n "$NEWEST" ]; then
        CARGO="$(find_cargo || true)"
        if [ -n "$CARGO" ]; then
            echo "los: source changed -- rebuilding (cargo build --release)" >&2
            (cd "$SRC" && "$CARGO" build --release --quiet) >&2 \
                || echo "los: rebuild failed -- running the previous binary" >&2
        fi
    fi
    [ -x "$BIN" ] && exec "$BIN" "$@"
fi

exec "$SELF_DIR/los.bin" "$@"
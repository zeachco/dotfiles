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

# cargo: on PATH first (the user's active toolchain), then one of the usual
# installs -- a systemd/launchd unit gets a minimal PATH, and the daemon must
# still be able to rebuild itself. Every candidate must pass a `cargo
# --version` check, not just exist: the mise shim on PATH
# (~/.local/share/mise/shims/cargo) errors with "No version is set for shim:
# cargo" when mise pins no rust version and no real cargo is on its fallback
# PATH (the daemon's is), and trusting it would fail every rebuild and run the
# previous binary. The rustup cargo at ~/.cargo/bin/cargo works in any
# environment, so it is the fallback that has to be reached.
find_cargo() {
    for c in "$(command -v cargo 2>/dev/null)" \
             "$HOME/.cargo/bin/cargo" \
             "$HOME/.local/share/mise/shims/cargo" \
             /opt/homebrew/bin/cargo \
             /usr/local/bin/cargo; do
        [ -n "$c" ] && [ -x "$c" ] || continue
        "$c" --version >/dev/null 2>&1 && { printf '%s' "$c"; return 0; }
    done
    return 1
}

if [ -d "$SRC/src" ]; then
    BIN="$SRC/target/release/los"
    # LOS_NO_REBUILD skips the freshness check and the rebuild. "Run what is
    # there" means the source binary as it stands: falling through to los.bin
    # here would run an old build with no rebuild and no visible reason -- the
    # exact failure this knob must not cause. los.bin stays the fallback for a
    # box without a source tree.
    if [ -z "${LOS_NO_REBUILD:-}" ]; then
        # Anything that feeds a rebuild and is newer than the binary: the
        # sources, the addons, the manifest, the build script, the lockfile.
        # find's -newer is the portable comparison (test -nt is not POSIX).
        NEWEST=""
        if [ ! -x "$BIN" ] || [ -n "$(find "$SRC/src" -newer "$BIN" -print -quit 2>/dev/null)" ] ||
            { [ -d "$SRC/addons" ] && [ -n "$(find "$SRC/addons" -newer "$BIN" -print -quit 2>/dev/null)" ]; }; then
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
                # The same feature rule as setup.sh, through build-lib.sh:
                # every addon is attempted; one that does not compile here is
                # dropped from this rebuild instead of failing the whole thing
                # (the previous binary runs when even the core fails).
                if [ -f "$SRC/build-lib.sh" ]; then
                    # shellcheck source=/dev/null
                    . "$SRC/build-lib.sh"
                    # build-lib.sh reads both (los_try_build runs them).
                    # shellcheck disable=SC2034
                    CARGO_BIN="$CARGO"
                    # shellcheck disable=SC2034
                    LOS_MANIFEST="$SRC/Cargo.toml"
                    if los_build_degrading "$(los_default_features)" >&2; then
                        [ -n "$LOS_BUILD_DROPPED" ] &&
                            echo "los: rebuilt without addon(s) that failed to compile:$LOS_BUILD_DROPPED" >&2
                    else
                        echo "los: rebuild failed -- running the previous binary" >&2
                    fi
                else
                    echo "los: rebuild skipped -- no build-lib.sh in $SRC" >&2
                fi
            fi
        fi
    fi
    [ -x "$BIN" ] && exec "$BIN" "$@"
fi

exec "$SELF_DIR/los.bin" "$@"
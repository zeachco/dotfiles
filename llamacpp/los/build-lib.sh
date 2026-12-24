# build-lib.sh -- the shared "build, minus the addons that do not compile"
# logic. Sourced by setup.sh (bash) and los.sh (/bin/sh); keep this POSIX:
# los.sh runs under a minimal shell, and `local` is the one extension both
# bash-in-sh-mode and dash support.
#
# WHY: cargo features are compile-time switches -- a feature whose code does
# not compile fails the WHOLE crate build. To keep one broken addon from
# taking the los build down with it (the rule: an addon that fails to compile
# on a box is disabled there), this library degrades the feature set: build
# the full set; on failure, drop one feature at a time and retry, until
# something builds or only the core is left. Feature failures are monotonic
# (a superset of a failing set fails too), so the first success is always a
# maximal working set and the retries stay cheap.
#
# Usage:
#   . build-lib.sh
#   CARGO_BIN=<a working cargo>
#   LOS_MANIFEST=<path to Cargo.toml>
#   los_build_degrading "$(los_default_features)"
#
# On success:
#   LOS_BUILD_FEATURES  the space-separated set that built ("" = core only)
#   LOS_BUILD_DROPPED   the space-separated features that did not compile
# On failure (even the core does not build): non-zero return, lists unchanged.
# Cargo's own output is never suppressed: the compiler errors are the
# explanation for whatever got dropped.

LOS_BUILD_FEATURES=""
LOS_BUILD_DROPPED=""

los_default_features() {
    # The feature set every box attempts. monitoring and voice need no
    # hardware (they degrade at runtime, not at compile time), so they are
    # always attempted; build-lib.sh drops a feature that does not compile.
    # framework-rgb needs framework_tool: it is attempted only where the tool
    # is on PATH -- the addon would fail to find its hardware otherwise.
    _los_df="monitoring voice"
    command -v framework_tool >/dev/null 2>&1 && _los_df="$_los_df framework-rgb"
    printf '%s' "$_los_df"
}

los_try_build() {
    # $1: comma-joined feature list; "" = core only.
    if [ -n "$1" ]; then
        "$CARGO_BIN" build --release --manifest-path "$LOS_MANIFEST" --quiet --features "$1"
    else
        "$CARGO_BIN" build --release --manifest-path "$LOS_MANIFEST" --quiet
    fi
}

los_build_degrading() {
    # $1: space-separated feature list to attempt. Resets both result lists.
    LOS_BUILD_FEATURES=""
    LOS_BUILD_DROPPED=""
    _los_build_rec "$1"
}

_los_join() {
    # $1: space-separated list -> comma-separated (the --features form).
    _los_j=""
    for _los_f in $1; do
        [ -n "$_los_j" ] && _los_j="$_los_j,"
        _los_j="$_los_j$_los_f"
    done
    printf '%s' "$_los_j"
}

_los_drop() {
    # $1: space-separated list, $2: feature -> prints the list minus $2.
    _los_out=""
    for _los_f in $1; do
        [ "$_los_f" = "$2" ] && continue
        [ -n "$_los_out" ] && _los_out="$_los_out "
        _los_out="$_los_out$_los_f"
    done
    printf '%s' "$_los_out"
}

_los_build_rec() {
    local feats="$1" f saved rest
    if los_try_build "$(_los_join "$feats")"; then
        LOS_BUILD_FEATURES="$feats"
        return 0
    fi
    # The core failing is a real failure: nothing to degrade to.
    [ -n "$feats" ] || return 1
    # Pass 1: try every single-drop subset directly. These are the largest
    # subsets left, and trying them all before any deeper drop is what keeps
    # the first success maximal (a depth-first order can return the core set
    # while a one-drop sibling would have built).
    for f in $feats; do
        rest="$(_los_drop "$feats" "$f")"
        if los_try_build "$(_los_join "$rest")"; then
            LOS_BUILD_FEATURES="$rest"
            LOS_BUILD_DROPPED="${LOS_BUILD_DROPPED:+$LOS_BUILD_DROPPED }$f"
            return 0
        fi
    done
    # Pass 2: no single drop works -- two addons are broken at once, say.
    # Recurse; a failed attempt restores the dropped list.
    for f in $feats; do
        rest="$(_los_drop "$feats" "$f")"
        saved="$LOS_BUILD_DROPPED"
        LOS_BUILD_DROPPED="${LOS_BUILD_DROPPED:+$LOS_BUILD_DROPPED }$f"
        if _los_build_rec "$rest"; then
            return 0
        fi
        LOS_BUILD_DROPPED="$saved"
    done
    return 1
}
# shellcheck shell=bash
# The llama.cpp resource cap. SOURCED, not executed.
#
# The LOS_CAP_* constants and los_cap_* functions are read by the callers
# (bin/dotfiles-stack, the install scripts), not here, so SC2034 is silenced
# file-wide for that reason.
# shellcheck disable=SC2034
#
# One number, in percent (10-100, default 90), says how much of this machine
# the router can use. The other processes keep the remaining part. The stacks
# wizard (bin/dotfiles-stack) asks for it and writes `llamacpp_cap = N` to
# profile.toml. LOS_CAP=N in the environment overrides the file.
#
# llama-server has no GPU utilization flag: a generation that runs uses the
# full GPU. The cap therefore drives the two limits the server does have:
#   --models-memory-margin   (100 - cap)% of the GPU memory stays free
#   --threads/--threads-batch   cap% of the usual CPU thread count
#
# A missing key means "no cap chosen": each install.sh keeps its old values.
#
# PORTABILITY: bash 3.2 (macOS). No associative arrays, ${var,,}, mapfile.

LOS_CAP_DEFAULT=90
LOS_CAP_MIN=10
LOS_CAP_MAX=100

# los_cap_clamp <n>: print n clamped to 10-100. Fails when n is not a number.
los_cap_clamp() {
  local n="${1%\%}"
  [[ "$n" =~ ^[0-9]+$ ]] || return 1
  n=$((10#$n))
  ((n < LOS_CAP_MIN)) && n=$LOS_CAP_MIN
  ((n > LOS_CAP_MAX)) && n=$LOS_CAP_MAX
  printf '%s\n' "$n"
}

# The cap this box chose, clamped. Prints nothing when no cap is set.
los_cap_percent() {
  local file="${PROFILE_TOML:-${DOT_DIR:-$HOME/dotfiles}/profile.toml}" val=""
  if [[ -n "${LOS_CAP:-}" ]]; then
    val="$LOS_CAP"
  elif [[ -f "$file" ]]; then
    val="$(sed -n 's/#.*//; s/^[[:space:]]*llamacpp_cap[[:space:]]*=[[:space:]]*"\{0,1\}\([0-9]*\).*/\1/p' "$file" | head -n 1)"
  fi
  [[ -n "$val" ]] || return 0
  los_cap_clamp "$val" || true
}

# los_cap_file_percent: the cap chosen in profile.toml, ignoring any LOS_CAP
# override in the environment. Callers that show or keep the stored cap use it
# so a session with LOS_CAP set cannot masquerade as the machine's choice.
los_cap_file_percent() {
  # The empty assignment is the temporary-unset idiom; SC1007 is a false
  # positive for it (it wants `LOS_CAP=`, which would not run the command).
  # shellcheck disable=SC1007
  LOS_CAP= los_cap_percent
}

# Total GPU memory in MiB, or nothing when it cannot be read.
#   Linux (amdgpu): the largest mem_info_gtt_total.
#   macOS (Metal): iogpu.wired_limit_mb, or 75% of RAM when that sysctl is 0.
los_cap_device_mib() {
  local sysctl=sysctl
  if [[ "$(uname -s)" == Darwin ]]; then
    [[ -x /usr/sbin/sysctl ]] && sysctl=/usr/sbin/sysctl
    local wired bytes
    wired="$("$sysctl" -n iogpu.wired_limit_mb 2>/dev/null || echo 0)"
    if [[ "$wired" =~ ^[0-9]+$ ]] && ((wired > 0)); then
      printf '%s\n' "$wired"
      return 0
    fi
    bytes="$("$sysctl" -n hw.memsize 2>/dev/null || true)"
    [[ "$bytes" =~ ^[0-9]+$ ]] || return 0
    printf '%s\n' $((bytes / 1048576 * 3 / 4))
    return 0
  fi
  local f bytes best=0
  for f in /sys/class/drm/card*/device/mem_info_gtt_total; do
    [[ -r "$f" ]] || continue
    bytes="$(cat "$f" 2>/dev/null)"
    [[ "$bytes" =~ ^[0-9]+$ ]] || continue
    ((bytes > best)) && best=$bytes
  done
  ((best > 0)) && printf '%s\n' $((best / 1048576))
  return 0
}

# los_cap_margin_mib <cap>: MiB of GPU memory to keep free. Prints nothing
# when the GPU memory size is unknown.
los_cap_margin_mib() {
  local cap="$1" total
  total="$(los_cap_device_mib)"
  [[ -n "$total" ]] || return 0
  printf '%s\n' $((total * (100 - cap) / 100))
}

# los_cap_threads <cap> <base>: cap% of the base thread count, at least 1.
los_cap_threads() {
  local n=$(($2 * $1 / 100))
  ((n < 1)) && n=1
  printf '%s\n' "$n"
}

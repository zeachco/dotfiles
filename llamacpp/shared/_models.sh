# The router's model list -- ONE reader for the bash layer. SOURCED, not executed.
#
# Every bash caller of GET /v1/models used to carry its own curl + inline python:
# los-models, the resident-id filter behind los-snapshot / los-restore / los-drain,
# los-load's listing and status poll, the menu's idle drain, the two update.sh
# scripts, and _ai_tools.sh's resolver (a grep/sed that matched every "id" key in
# the body, nested objects included). The status normalization -- `status` is a
# dict on the current router but was a bare string on earlier ones -- was
# re-implemented in each of them, and the two update.sh copies handled only the
# dict form: a string status crashed their parser, and the script then called an
# alive router unreadable. This file is where that one decision lives now.
#
# The rich readers stay separate on purpose: the `los` menu snapshot and the
# los-status plugin render per-model detail (status.args, preset, meta), and
# bin/llamacpp-sync and pi's llamacpp-discover.ts rebuild the clients' model defs --
# they need the whole body, not just ids. What is unified here is the id/status layer.
#
# PORTABILITY: bash 3.2 (macOS), and sourced by BOTH bash and zsh (profile.sh), so
# no BASH_SOURCE and no arrays. Sourced from _llama.sh, _los_menu.sh, _ai_tools.sh
# and the two update.sh scripts; the guard below makes a double source a no-op.

if [[ -n "${_LOS_MODELS_LOADED:-}" ]]; then return 0; fi
_LOS_MODELS_LOADED=1

# _los_filter_models [mode] -- stdin: a /v1/models body, stdout: one line per model.
#   all (default)  the id of every model the router serves
#   resident       the id of every model holding memory: loaded, loading or sleeping
#   loaded         the id of every model loaded right now. Callers that probe /slots
#                  pass this: a probe on a sleeping model would RELOAD its weights.
#   status         "<id><TAB><status>" for every model, for listings that show state
#
# An entry without a string id is skipped (the old los-models did; one malformed
# entry must not kill the list). A body that does not parse exits non-zero with
# empty stdout, so a caller can tell "the router serves no models" (rc 0, no
# lines) from "the router said something else" (rc != 0).
_los_filter_models() {
  python3 -c '
import sys, json
mode = sys.argv[1] if len(sys.argv) > 1 else "all"
if mode == "status":
    keep, show = None, True
elif mode == "resident":
    keep, show = ("loaded", "loading", "sleeping"), False
elif mode == "loaded":
    keep, show = ("loaded",), False
elif mode == "all":
    keep, show = None, False
else:
    sys.exit("unknown mode: %s" % mode)
for m in json.load(sys.stdin).get("data", []):
    if not isinstance(m.get("id"), str):
        continue
    st = m.get("status")
    v = st.get("value") if isinstance(st, dict) else st
    if keep is None or v in keep:
        print("%s\t%s" % (m["id"], v) if show else m["id"])
' "${1:-all}" 2>/dev/null
}

# _los_model_ids <url> [mode] [timeout-secs] -- one GET of <url>/v1/models, one
# filter. Prints the ids per the mode; exits non-zero with empty output when the
# router did not answer, the body did not parse, or python3 is missing. Callers
# print their own error messages -- the messages here would only say "curl failed".
_los_model_ids() {
  local url="$1" mode="${2:-all}" timeout="${3:-5}" body
  command -v python3 >/dev/null 2>&1 || return 1
  body=$(curl -fs -m "$timeout" "$url/v1/models" 2>/dev/null) || return 1
  printf '%s' "$body" | _los_filter_models "$mode"
}
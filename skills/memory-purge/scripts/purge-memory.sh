#!/usr/bin/env bash
# memory-purge: report or purge local agent memory directories.
#
# A memory dir holds one MEMORY.md index (injected into every agent session)
# plus one file per topic. Over time they fill with stale and orphan entries
# that only bloat the harness context.
#
# Usage:
#   purge-memory.sh report [--days N] [DIR...]
#   purge-memory.sh purge  [--days N] [--push] [DIR...]
#
#   DIR     memory directories; default: ~/.pi/agent/memory ~/.agents/memory
#   --days  topics whose last_updated (or created) is older than N days count
#           as stale (default 90); files without a frontmatter date fall back
#           to mtime
#   --push  push the git snapshot after purging (needs a remote)
#
# report is read-only. purge deletes stale and orphan topic files, drops
# broken index lines, and commits the result when DIR is a git repo, so
# deleted content stays recoverable in history. Entries marked [pin] in the
# index are never touched.

set -u

DAYS=90
PUSH=0
MODE=""
DIRS=""

die() { printf 'purge-memory: %s\n' "$1" >&2; exit 1; }

usage() { sed -n '3,22p' "$0" | sed 's/^# \{0,1\}//'; }

while [ $# -gt 0 ]; do
  case "$1" in
    report|purge)
      [ -z "$MODE" ] || die "one mode only: report or purge"
      MODE="$1" ;;
    --days)
      shift
      DAYS="${1:-}"
      case "$DAYS" in ''|*[!0-9]*) die "--days needs a number" ;; esac ;;
    --push)
      PUSH=1 ;;
    -h|--help)
      usage; exit 0 ;;
    -*)
      die "unknown option: $1" ;;
    *)
      DIRS="$DIRS $1" ;;
  esac
  shift
done

[ -n "$MODE" ] || die "need a mode: report or purge"
[ -n "$DIRS" ] || DIRS="$HOME/.pi/agent/memory $HOME/.agents/memory"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# ---- index parsing --------------------------------------------------------

# Topic files in DIR: every top-level .md except the index and the docs.
topic_files() {
  find "$1" -maxdepth 1 -type f -name '*.md' \
       ! -name 'MEMORY.md' ! -name 'README.md' ! -name 'HANDOFF.md' \
       -exec basename {} \; | sort
}

# Filenames referenced by index entry lines, one per line.
referenced_files() {
  [ -f "$1" ] || return 0
  grep '^- \[' "$1" | grep -F '](' \
    | sed -E 's/^- \[[^]]*\]\(([^)]*)\).*/\1/' | sort
}

# Filenames of pinned entries (index lines carrying the [pin] marker).
pinned_files() {
  [ -f "$1" ] || return 0
  grep -F '[pin]' "$1" | sed -E 's/.*\]\(([^)]*)\).*/\1/' | sort
}

# ---- classification -------------------------------------------------------

# Cutoff date (YYYY-MM-DD) $DAYS days back, portable across GNU and BSD date.
stale_cutoff() {
  if date -d @0 >/dev/null 2>&1; then
    date -d "${DAYS} days ago" +%F 2>/dev/null || date -d "-${DAYS} days" +%F
  else
    date -v-"${DAYS}"d +%F
  fi
}

# Frontmatter date of a topic file: last_updated, else created (YYYY-MM-DD).
file_date() {
  local v
  v="$(sed -nE 's/^last_updated:[[:space:]]*([0-9]{4}-[0-9]{2}-[0-9]{2}).*/\1/p' "$1" | head -1)"
  [ -n "$v" ] || v="$(sed -nE 's/^created:[[:space:]]*([0-9]{4}-[0-9]{2}-[0-9]{2}).*/\1/p' "$1" | head -1)"
  printf '%s' "$v"
}

# Fills TMP/stale, TMP/orphans, TMP/broken, TMP/delete for DIR.
# Stale: unpinned topic whose last_updated (or created) is before the cutoff.
# Orphan: topic with no index line. Broken: index line whose file is missing.
classify() {
  local d="$1" index="$2" f fd cutoff
  : > "$TMP/stale"; : > "$TMP/orphans"; : > "$TMP/broken"; : > "$TMP/delete"

  topic_files "$d" > "$TMP/topics"
  referenced_files "$index" > "$TMP/referenced"
  pinned_files "$index" > "$TMP/pinned"
  cutoff="$(stale_cutoff)"

  while IFS= read -r f; do
    [ -n "$f" ] || continue
    grep -qxF -- "$f" "$TMP/pinned" && continue
    fd="$(file_date "$d/$f")"
    if [ -n "$fd" ]; then
      # ISO dates compare correctly as strings.
      if [[ "$fd" < "$cutoff" ]]; then
        printf '%s\n' "$f" >> "$TMP/stale"
      fi
    elif [ -n "$(find "$d/$f" -maxdepth 0 -mtime "+$DAYS" 2>/dev/null)" ]; then
      printf '%s\n' "$f" >> "$TMP/stale"   # no frontmatter date: use mtime
    fi
  done < "$TMP/topics"
  sort -o "$TMP/stale" "$TMP/stale"

  grep -vxFf "$TMP/referenced" "$TMP/topics" > "$TMP/orphans" 2>/dev/null || true

  while IFS= read -r f; do
    [ -n "$f" ] && [ ! -e "$d/$f" ] && printf '%s\n' "$f" >> "$TMP/broken"
  done < "$TMP/referenced"

  sort -u "$TMP/stale" "$TMP/orphans" | grep -vxFf "$TMP/pinned" > "$TMP/delete" 2>/dev/null || true
}

count_lines() {
  if [ -f "$1" ]; then grep -c . "$1"; else printf '0\n'; fi
}

# ---- report ---------------------------------------------------------------

report_dir() {
  local d="$1" index="$2"
  if [ ! -d "$d" ]; then
    printf '== %s\n   (missing, skipped)\n' "$d"
    return
  fi
  if [ ! -f "$index" ]; then
    printf '== %s\n   (no MEMORY.md index, skipped)\n' "$d"
    return
  fi
  classify "$d" "$index"
  local n_topics n_entries n_pinned size
  n_topics="$(count_lines "$TMP/topics")"
  n_entries="$(grep -c '^- \[' "$index" 2>/dev/null)"
  n_pinned="$(count_lines "$TMP/pinned")"
  size="$(du -sh "$d" | awk '{print $1}')"

  printf '== %s\n' "$d"
  printf '   topics: %s files (%s)   index entries: %s (pinned: %s)\n' \
    "$n_topics" "$size" "${n_entries:-0}" "$n_pinned"
  printf '   stale (last_updated before %s, unpinned): %s\n' \
    "$(stale_cutoff)" "$(count_lines "$TMP/stale")"
  printf '   orphan files (no index line): %s\n' "$(count_lines "$TMP/orphans")"
  printf '   broken index lines (file missing): %s\n' "$(count_lines "$TMP/broken")"
  if [ "$MODE" = "report" ]; then
    for f in stale orphans broken; do
      if [ -s "$TMP/$f" ]; then
        printf '   -- %s:\n' "$f"
        sed 's/^/      /' "$TMP/$f"
      fi
    done
  fi
}

# ---- purge ----------------------------------------------------------------

purge_dir() {
  local d="$1" index="$2" f n_stale n_orphan n_broken
  # A memory index written in the last minute means another session is
  # active; the purge can race its writes.
  if [ -n "$(find "$index" -mmin -1 2>/dev/null)" ]; then
    printf '== %s\n' "$d"
    printf '   warning: MEMORY.md changed in the last minute; another session\n'
    printf '   may be writing. Purging now can race those writes.\n'
  fi
  classify "$d" "$index"
  n_stale="$(count_lines "$TMP/stale")"
  n_orphan="$(count_lines "$TMP/orphans")"
  n_broken="$(count_lines "$TMP/broken")"

  while IFS= read -r f; do
    [ -n "$f" ] && rm -f "$d/$f"
  done < "$TMP/delete"

  # Rewrite the index: drop lines whose file was deleted or never existed.
  local line rest file
  : > "$TMP/index.new"
  while IFS= read -r line; do
    file=""
    case "$line" in
      "- ["*)
        rest="${line#*](}"
        if [ "$rest" != "$line" ]; then
          case "$rest" in
            *")"*) file="${rest%%)*}" ;;
          esac
        fi
        ;;
    esac
    if [ -n "$file" ]; then
      grep -qxF -- "$file" "$TMP/delete" && continue
      [ -e "$d/$file" ] || continue   # broken reference
    fi
    printf '%s\n' "$line" >> "$TMP/index.new"
  done < "$index"
  cat "$TMP/index.new" > "$index"

  printf '== %s\n' "$d"
  printf '   removed: %s stale, %s orphan, %s broken index lines\n' \
    "$n_stale" "$n_orphan" "$n_broken"

  # Git snapshot: the memory dir is usually a private repo, so the deleted
  # content stays recoverable from history.
  if git -C "$d" rev-parse --git-dir >/dev/null 2>&1; then
    git -C "$d" add -A 2>/dev/null
    if git -C "$d" diff --cached --quiet 2>/dev/null; then
      printf '   git: nothing to commit\n'
    else
      git -C "$d" commit -q -m \
        "memory purge: removed $n_stale stale, $n_orphan orphan topics, $n_broken broken index lines" \
        && printf '   git: committed snapshot\n'
      if [ "$PUSH" -eq 1 ]; then
        if git -C "$d" remote 2>/dev/null | grep -q .; then
          git -C "$d" push -q && printf '   git: pushed\n' \
            || printf '   git: push failed\n' >&2
        else
          printf '   git: no remote, push skipped\n'
        fi
      fi
    fi
  else
    printf '   git: not a repo, no snapshot\n'
  fi
}

# ---- main -----------------------------------------------------------------

for d in $DIRS; do
  index="$d/MEMORY.md"
  if [ "$MODE" = "report" ]; then
    report_dir "$d" "$index"
  else
    if [ ! -d "$d" ] || [ ! -f "$index" ]; then
      printf '== %s\n   (missing or no index, skipped)\n' "$d"
      continue
    fi
    purge_dir "$d" "$index"
  fi
done
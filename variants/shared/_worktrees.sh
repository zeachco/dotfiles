#!/usr/bin/env bash

# ==============================================================================
# HERDR & WORKTREE UTILITIES
# ==============================================================================

# Open another tab on the same worktree in an existing Herdr workspace.
# Usage: _wt_new_tab <workspace_id> <cwd> <label>  ->  "<tab_id>\t<pane_id>"
_wt_new_tab() {
  herdr tab create --workspace "$1" --cwd "$2" --label "$3" --no-focus 2>/dev/null |
    jq -r '[(.result.tab.tab_id // ""), (.result.root_pane.pane_id // "")] | @tsv' 2>/dev/null
}

# Open a Herdr workspace on a branch's worktree, with a tab per job: edit
# and a throwaway setup tab (see the layout comment further down).
# Usage: herdr_branch_repo <branch|PR url|JIRA url> [label] [--pr=N]
# --pr=N labels the space "#N: <branch>" from the start and hands the number to
# tab_autoname, so the space is identifiable before the async rename lands.
herdr_branch_repo() {
  if [ -z "$HERDR_ENV" ]; then
    echo "Error: Not in a Herdr session"
    return 1
  fi

  if ! git rev-parse --git-dir > /dev/null 2>&1; then
    echo "Error: Not in a git repository"
    return 1
  fi

  local branch_name="" tab_label="" pr_number="" arg
  for arg in "$@"; do
    case "$arg" in
    --pr=*) pr_number="${arg#*=}" ;;
    *)
      if [ -z "$branch_name" ]; then
        branch_name="$arg"
      else
        tab_label="$arg"
      fi
      ;;
    esac
  done
  branch_name="${branch_name:-main}"

  local tab_prefix=""
  case "$branch_name" in
    https://github.com/*/*/pull/*)
      branch_name="${branch_name%/}"
      branch_name="${branch_name##*/}"
      tab_prefix="pr-${branch_name}"
      ;;
    https://*.atlassian.net/browse/*)
      branch_name="${branch_name%/}"
      branch_name="${branch_name##*/}"
      tab_prefix="jira-${branch_name}"
      ;;
    *)
      if echo "$branch_name" | grep -qE "^${JIRA_PREFIX:-[A-Z]+-}[0-9]+$"; then
        tab_prefix="jira-${branch_name}"
      fi
      ;;
  esac

  local repo_root
  repo_root="$(git rev-parse --show-toplevel)"
  local repo_name
  repo_name="$(basename "$repo_root")"
  local tab_name="${repo_name}:${branch_name}"
  if [ -n "$tab_label" ]; then
    tab_name="${repo_name}:${tab_label}"
  elif [ -n "$pr_number" ]; then
    # key the space on the PR number immediately: all_my_prs dedups on it, so
    # it must not depend on the async tab_autoname rename having landed
    tab_name="#${pr_number}: ${branch_name}"
  elif [ -n "$tab_prefix" ]; then
    tab_name="$tab_prefix"
  fi
  local worktree_base="$HOME/worktrees/$repo_name"
  local worktree_path="$worktree_base/$branch_name"

  # Let Herdr own the Git worktree: `worktree create`/`open` runs `git
  # worktree add` (or checks out the existing one) and opens a fresh
  # workspace/tab/pane for it in a single call, so there is no more tab or
  # pane juggling to do by hand here.
  local result new_worktree=0
  if [ "$branch_name" = "main" ] || [ "$branch_name" = "master" ]; then
    # For main/master, just open the repo root directly
    result=$(herdr workspace create --cwd "$repo_root" --label "$tab_name" --focus)
  elif [ -d "$worktree_path" ]; then
    echo "Worktree already exists at: $worktree_path"
    # --path and --branch are mutually exclusive here; the path is what we know
    result=$(herdr worktree open --cwd "$repo_root" --path "$worktree_path" --label "$tab_name" --focus)
  else
    mkdir -p "$worktree_base"
    # Herdr checks out `--branch` only when it is an *existing local* branch;
    # otherwise it creates a fresh one from --base/HEAD (i.e. main) — so a
    # branch that only exists on origin would silently start from main. Make
    # sure a local branch exists first. A name that exists nowhere still falls
    # through to Herdr, which creates it from main (the intended new-work flow).
    if ! git show-ref --verify --quiet "refs/heads/$branch_name"; then
      git fetch --quiet --prune origin 2>/dev/null
      if git show-ref --verify --quiet "refs/remotes/origin/$branch_name"; then
        echo "Tracking origin/$branch_name as a local branch..."
        git branch --track "$branch_name" "origin/$branch_name" || return 1
      fi
    fi
    echo "Creating worktree for $branch_name..."
    new_worktree=1
    result=$(herdr worktree create --cwd "$repo_root" --branch "$branch_name" --path "$worktree_path" --label "$tab_name" --focus)
  fi
  if [ $? -ne 0 ]; then
    echo "Error: Failed to open the worktree in Herdr"
    return 1
  fi
  if [ "$new_worktree" -eq 1 ] && [ -f "$repo_root/.env" ]; then
    if ! cp "$repo_root/.env" "$worktree_path/.env"; then
      echo "Error: Failed to copy $repo_root/.env to $worktree_path/.env"
      return 1
    fi
  fi

  local target_path tab_id workspace_id root_pane already_open
  target_path=$(echo "$result" | jq -r '.result.worktree.path // empty')
  target_path="${target_path:-$repo_root}"
  tab_id=$(echo "$result" | jq -r '.result.tab.tab_id // empty')
  # the sidebar rows are keyed on the workspace label, not the tab's, so
  # tab_autoname needs the workspace id too — see its --workspace-id
  workspace_id=$(echo "$result" | jq -r '.result.workspace.workspace_id // empty')
  root_pane=$(echo "$result" | jq -r '.result.root_pane.pane_id // empty')
  if [ -z "$tab_id" ] || [ -z "$root_pane" ]; then
    echo "Error: unexpected response from herdr"
    return 1
  fi

  # Herdr already had this worktree open and handed back its existing tab. Its
  # answer beats any label match: a space renamed by tab_autoname before its PR
  # existed carries neither "#<number>: " nor "<repo>:<branch>". Stop here —
  # running the pane commands again would cd and restart the editor on top of
  # whatever is running in those panes. Return 2 so callers can count it apart.
  already_open=$(echo "$result" | jq -r '.result.already_open // false')
  if [ "$already_open" = "true" ]; then
    echo "Already open in tab id $tab_id at $target_path"
    return 2
  fi

  # Two tabs on the worktree, one workspace. The sidebar row is drawn from the
  # *workspace* label, so that one keeps the branch/PR name and the tabs are
  # named after what you do in them instead:
  #
  #   edit     devbox shell that opens the editor on `e .` once it is ready
  #   setup…   names the space, runs the repo's devbox setup, names it again
  #            now that a PR/commits may exist, then closes itself
  #
  # Only the setup tab runs the repo's init hook (DEVBOX_SETUP=1). The edit
  # shell enters with 0, so the two don't install dependencies on top of one
  # another.
  herdr tab rename "$tab_id" "edit" >/dev/null 2>&1
  # The devbox shell runs `e .` itself, on its first prompt (DOTFILES_INIT_CMD,
  # see profile.sh). Typing it into the pane instead raced the shell's and
  # devbox's startup and was regularly swallowed; appending it here with &&
  # would run it in the *outer* shell, after the devbox shell is exited.
  #
  # With a devbox.json the two tabs run one after the other, not staggered by a
  # timer: the edit shell touches a marker file right before `e .`, i.e. once
  # devbox has started and created .devbox, and the setup tab waits for that
  # marker before it starts. Without devbox nothing is shared, so both start at
  # once.
  #
  # The waiting belongs in the *pane* command, not in this function: `herdr pane
  # run` is async and returns at once, so a wait here would stall the caller
  # without delaying what actually launches.
  local marker="" init_cmd="e ."
  if [ -f "$target_path/devbox.json" ]; then
    # Created (not just named) by mktemp: a pre-created or symlinked marker in a
    # shared TMPDIR would let the setup tab start before devbox is ready. The
    # edit pane fills it in when it comes up; the setup tab waits for content.
    marker=$(mktemp "${TMPDIR:-/tmp}/wt-edit-ready.XXXXXX") || marker=""
    init_cmd="echo ready > \"$marker\"; e ."
  fi
  local edit_cmd="cd \"$target_path\" && DOTFILES_INIT_CMD='$init_cmd' DEVBOX_SETUP=0 ds"

  if [ -z "$workspace_id" ]; then
    herdr pane run "$root_pane" "$edit_cmd"
    [ -n "$marker" ] && rm -f "$marker"
    echo "Warning: could not resolve the workspace; only the edit tab was opened"
    echo "Space '$tab_name' ready at $target_path"
    return 0
  fi

  local setup_out setup_tab setup_pane setup_cmd autoname_cmd=""
  setup_out=$(_wt_new_tab "$workspace_id" "$target_path" "setup...")
  setup_tab=$(printf '%s' "$setup_out" | cut -f1)
  setup_pane=$(printf '%s' "$setup_out" | cut -f2)
  if [ -n "$setup_pane" ]; then
    # Auto-name the space from its own PR/commits when no explicit name was
    # given. --no-tab because the tabs carry roles now, not names — only the
    # workspace label is renamed. It runs twice: once up front so the sidebar
    # stops showing the raw branch name while the (slow) setup runs, once after
    # in case a PR or the first commits landed in the meantime.
    if [ -z "$tab_label" ] && [ "$branch_name" != "main" ] && [ "$branch_name" != "master" ]; then
      autoname_cmd="tab_autoname --no-tab --workspace-id=$workspace_id"
      [ -n "$pr_number" ] && autoname_cmd="$autoname_cmd --pr=$pr_number"
    fi
    setup_cmd="cd \"$target_path\""
    [ -n "$autoname_cmd" ] && setup_cmd="$setup_cmd; $autoname_cmd"
    # give the edit shell up to a minute to come up before touching devbox
    [ -n "$marker" ] && setup_cmd="$setup_cmd; for _ in \$(seq 1 120); do [ -s \"$marker\" ] && break; sleep 0.5; done; rm -f \"$marker\""
    # `ds` can't be used here: it opens an interactive shell that never hands
    # control back, so nothing after it would ever run and this tab would never
    # close. `devbox run` runs the very same init hook and returns.
    setup_cmd="$setup_cmd; DEVBOX_SETUP=1 devbox run -- true"
    [ -n "$autoname_cmd" ] && setup_cmd="$setup_cmd; $autoname_cmd"
    # last thing: this takes down the pane running it
    [ -n "$setup_tab" ] && setup_cmd="$setup_cmd; herdr tab close $setup_tab"
    herdr pane run "$setup_pane" "$setup_cmd"
  fi

  herdr pane run "$root_pane" "$edit_cmd"

  echo "Space '$tab_name' ready at $target_path (tabs: edit, setup...)"
}
_set wt "herdr_branch_repo"

# Which forge the current repo lives on: "gitlab" or "github". Reads the
# origin URL (gitlab.com and self-hosted gitlab.* names) and falls back to
# the hosts glab is authenticated against, so an unbranded self-hosted
# GitLab still counts. Anything else is GitHub. Override with GIT_FORGE.
_git_forge() {
  if [ -n "$GIT_FORGE" ]; then
    echo "$GIT_FORGE"
    return
  fi
  local url host
  url=$(git remote get-url origin 2>/dev/null)
  case "$url" in
  *gitlab*)
    echo gitlab
    return
    ;;
  esac
  host=$(printf '%s' "$url" | sed -E 's#^[a-z+]+://##; s#^[^@]*@##; s#[:/].*$##')
  if [ -n "$host" ] && grep -qs "^  ${host}:" "${XDG_CONFIG_HOME:-$HOME/.config}/glab-cli/config.yml"; then
    echo gitlab
    return
  fi
  echo github
}

# gh/glab front: `pr_cli checkout 12`, `pr_cli view --web`, `pr_cli list`
# run `gh pr ...` on GitHub and `glab mr ...` on GitLab. "--mine" is the one
# portable filter: it becomes --author @me / --author <username>.
pr_cli() {
  local forge args=() a
  forge=$(_git_forge)
  for a in "$@"; do
    if [ "$a" = "--mine" ]; then
      if [ "$forge" = gitlab ]; then
        args+=(--author "$(glab api user --jq .username </dev/null 2>/dev/null)")
      else
        args+=(--author "@me")
      fi
    else
      args+=("$a")
    fi
  done
  if [ "$forge" = gitlab ]; then
    glab mr "${args[@]}"
  else
    gh pr "${args[@]}"
  fi
}
_set pr "pr_cli checkout"
_set prs "pr_cli list --mine"
_set opr "pr_cli view --web"

# Fetch all my open PRs for this repo and create a Herdr workspace (wt)
# for each one, using the PR's actual branch for the worktree
all_my_prs() {
  if [ -z "$HERDR_ENV" ]; then
    echo "Error: Not in a Herdr session"
    return 1
  fi
  _git_check_repo || return 1

  local repo_name
  repo_name=$(basename "$(git rev-parse --show-toplevel)")

  echo "Fetching your open PRs..."
  local prs
  if [ "$(_git_forge)" = gitlab ]; then
    prs=$(pr_cli list --mine --output json \
      --jq '.[] | (.iid|tostring) + " " + .source_branch' </dev/null)
  else
    prs=$(pr_cli list --mine --state open --json number,headRefName \
      --jq '.[] | (.number|tostring) + " " + .headRefName' </dev/null)
  fi
  if [ $? -ne 0 ]; then
    echo "Error: failed to list PRs (is gh/glab authenticated?)"
    return 1
  fi
  if [ -z "$prs" ]; then
    echo "No open PRs found."
    return 0
  fi

  # dedup on the *workspace* labels: wt's tabs are named after their job
  # (edit/setup), the space is what carries the PR/branch name
  local open_spaces
  open_spaces=$(herdr workspace list 2>/dev/null | jq -r '.result.workspaces[].label')

  # make sure the PR branches are known locally before creating worktrees
  git fetch origin --quiet </dev/null 2>/dev/null

  # the PR list is fed in on fd 3, not stdin: anything in the loop that reads
  # stdin (a gh prompt, git asking for credentials) would otherwise swallow the
  # remaining lines and those PRs would silently never get a workspace
  local count=0 skipped=0 failed=0 number branch
  local delay="${ALL_MY_PRS_DELAY:-5}"
  while read -r number branch <&3; do
    [ -z "$branch" ] && continue
    echo ""
    echo "=== PR #${number} (${branch}) ==="

    # Match every name a space for this PR can carry. "#<number>: ..." is given
    # at creation time and preserved by tab_autoname; "<repo>:<branch>" covers
    # spaces opened before PR-numbered names, whose autoname never landed, or
    # whose autoname deliberately fell back to it (no PR, or no summary).
    # Both are deterministic — dedup must not depend on the async rename.
    if printf '%s\n' "$open_spaces" | grep -q "^#${number}\([^0-9]\|$\)"; then
      echo "Skipping: a space starting with '#${number}' is already open."
      skipped=$((skipped + 1))
      continue
    fi
    if printf '%s\n' "$open_spaces" | grep -qxF "${repo_name}:${branch}"; then
      echo "Skipping: a space named '${repo_name}:${branch}' is already open."
      skipped=$((skipped + 1))
      continue
    fi

    # stagger the launches: opening spaces back to back makes herdr juggle
    # several workspace setups at once, so pause after each one actually
    # opened (skips cost nothing and don't wait)
    if [ "$count" -gt 0 ]; then
      echo "Waiting ${delay}s before opening the next workspace..."
      sleep "$delay"
    fi

    herdr_branch_repo "$branch" --pr="$number"
    case $? in
    0)
      count=$((count + 1))
      # keep the snapshot in step, in case the same PR shows up twice
      open_spaces=$(printf '%s\n#%s: %s' "$open_spaces" "$number" "$branch")
      ;;
    2)
      skipped=$((skipped + 1))
      ;;
    *)
      echo "Error: failed to open a workspace for PR #${number}"
      failed=$((failed + 1))
      ;;
    esac
  done 3<<EOF
$prs
EOF

  echo ""
  echo "Opened $count workspace(s); skipped $skipped already-open PR(s)."
  if [ "$failed" -gt 0 ]; then
    echo "Failed on $failed PR(s)."
  fi
  return 0
}
_set allprs "all_my_prs"

# List the open PRs waiting on a review from me or one of my teams and hand
# them to claude for a dry-run /zeachco-code-review: nothing is posted on the
# PRs, the findings land in the terminal. No devbox, no worktree, no herdr.
review_prs() {
  _git_check_repo || return 1

  local login teams
  login=$(gh api user --jq .login </dev/null 2>/dev/null)
  if [ -z "$login" ]; then
    echo "Error: gh is not authenticated"
    return 1
  fi
  # team-review-requested only matches teams spelled org/slug, so build the
  # query from the teams I belong to (none is fine: the @me clause stays)
  teams=$(gh api user/teams --paginate \
    --jq '.[] | "team-review-requested:" + .organization.login + "/" + .slug' </dev/null 2>/dev/null)

  echo "Fetching PRs waiting on $login or their teams..."
  local prs
  prs=$(gh pr list --state open --json number,title,author \
    --search "review-requested:@me" \
    --jq '.[] | "\(.number) \(.author.login): \(.title)"' </dev/null)
  local query
  for query in $teams; do
    prs=$(printf '%s\n%s' "$prs" "$(gh pr list --state open --json number,title,author \
      --search "$query" --jq '.[] | "\(.number) \(.author.login): \(.title)"' </dev/null)")
  done
  # my own PRs are not mine to review; dedup PRs requested from several sides
  prs=$(printf '%s\n' "$prs" | grep -v "^[0-9]* ${login}:" | awk 'NF && !seen[$1]++')
  if [ -z "$prs" ]; then
    echo "Nothing to review."
    return 0
  fi

  echo "$prs"
  local numbers
  numbers=$(printf '%s\n' "$prs" | awk '{print $1}' | tr '\n' ' ')
  echo ""
  claude --permission-mode auto "/zeachco-code-review --dry-run ${numbers% }"
}
_set review "review_prs"

worktree_branch_delete() {
  if ! git rev-parse --git-dir > /dev/null 2>&1; then
    echo "Error: Not in a git repository"
    return 1
  fi

  local repo_root
  repo_root="$(git rev-parse --show-toplevel)"
  local main_root
  main_root="$(git -C "$repo_root" worktree list --porcelain | head -n 1 | awk '{print $2}')"

  if [ "$repo_root" = "$main_root" ]; then
    echo "Error: Not in a worktree (you're in the main repo)"
    return 1
  fi

  local branch_name
  branch_name="$(git branch --show-current)"

  # Resolve the space this pane lives in *before* the worktree is removed, so it
  # can be closed once the removal succeeds. $HERDR_WORKSPACE_ID is what the
  # pane was started with; falling back through the tab covers a pane that has
  # since been moved.
  local workspace_id=""
  if [ -n "$HERDR_ENV" ]; then
    workspace_id="$HERDR_WORKSPACE_ID"
    if [ -z "$workspace_id" ] && [ -n "$HERDR_TAB_ID" ]; then
      workspace_id=$(herdr tab get "$HERDR_TAB_ID" 2>/dev/null | jq -r '.result.tab.workspace_id // empty')
    fi
  fi

  # Move to main repo root before removing the worktree
  cd "$main_root" || return 1

  echo "Removing worktree at $repo_root..."
  git worktree remove "$repo_root" --force

  if [ $? -ne 0 ]; then
    echo "Error: Failed to remove worktree"
    return 1
  fi

  # Delete the branch
  if [ -n "$branch_name" ] && git show-ref --verify --quiet "refs/heads/$branch_name"; then
    echo "Deleting branch $branch_name..."
    git branch -D "$branch_name"
  fi

  # Last thing: closing the space takes down every tab and pane in it, this
  # one included, so nothing can run after it.
  if [ -n "$workspace_id" ]; then
    echo "Worktree removed. Closing space $workspace_id in 2 seconds..."
    sleep 2
    herdr workspace close "$workspace_id"
  else
    echo "Worktree removed."
  fi
}
_set wtd "worktree_branch_delete"

# ==============================================================================
# JIRA WORKTREE UTILITIES
# ==============================================================================
# Utilities for working with JIRA tickets and GitHub PRs in git worktrees

# Check if URL is a GitHub PR
_is_github_pr_url() {
  echo "$1" | grep -qE '^https?://github\.com/.+/.+/pull/[0-9]+/?'
}

# Extract ticket identifier from URL or return as-is
# Supports JIRA URLs and GitHub PR URLs
_extract_ticket() {
  local input="$1"

  case "$input" in
    http://*|https://*)
      # Check if it's a GitHub PR URL
      if _is_github_pr_url "$input"; then
        # Return PR number prefixed with 'pr-'
        echo "$input" | grep -oE 'pull/[0-9]+' | sed 's/pull/pr/'
      else
        # Extract JIRA ticket number from URL
        local ticket
        ticket="$(echo "$input" | grep -oE '[A-Z]+-[0-9]+' | head -n 1)"
        if [ -z "$ticket" ]; then
          echo ""
          return 1
        fi
        echo "$ticket"
      fi
      ;;
    *)
      # Return as-is (plain ticket number)
      echo "$input"
      ;;
  esac
}

# Validate JIRA ticket format
_validate_jira_ticket() {
  local ticket="$1"
  if ! echo "$ticket" | grep -qE '^[A-Z]+-[0-9]+$'; then
    echo "Error: Invalid JIRA ticket format: $ticket"
    echo "Expected format: PROJECT-123 (e.g., PED-1234)"
    return 1
  fi
}

# Check if in git repository
_git_check_repo() {
  if ! git rev-parse --git-dir > /dev/null 2>&1; then
    echo "Error: Not in a git repository"
    return 1
  fi
}

# Get repository root and name
# Returns: "repo_root|repo_name"
_git_get_repo_info() {
  local repo_root
  repo_root="$(git rev-parse --show-toplevel)"
  local repo_name
  repo_name="$(basename "$repo_root")"
  echo "$repo_root|$repo_name"
}

# Check if worktree exists and prompt for deletion
# Args: worktree_path, branch_name, repo_root
# Returns: 0 to proceed, 1 to abort
_worktree_check_exists() {
  local worktree_path="$1"
  local branch_name="$2"
  local repo_root="$3"

  if [ -d "$worktree_path" ]; then
    echo "Worktree already exists at: $worktree_path"
    printf "Do you want to delete it and start fresh? [y/N] "
    read response

    if echo "$response" | grep -qE '^[yY]([eE][sS])?$'; then
      echo "Removing existing worktree..."
      cd "$repo_root" || return 1
      git worktree remove "$worktree_path" --force

      # Also delete the branch if it exists
      if git show-ref --verify --quiet "refs/heads/$branch_name"; then
        echo "Deleting branch $branch_name..."
        git branch -D "$branch_name"
      fi

      echo "Creating new worktree..."
      return 0
    else
      echo "Keeping existing worktree. Exiting..."
      return 1
    fi
  fi

  return 0
}

# Create new worktree
# Args: branch_name, worktree_path
_worktree_create() {
  local branch_name="$1"
  local worktree_path="$2"

  echo "Creating worktree for $branch_name..."
  git worktree add -b "$branch_name" "$worktree_path"

  if [ $? -ne 0 ]; then
    echo "Error: Failed to create worktree"
    return 1
  fi
}

# Initialize worktree from main branch
# Args: worktree_path
_worktree_init() {
  local worktree_path="$1"

  cd "$worktree_path" || return 1
  echo "Initializing worktree from clean main branch..."
  git fetch origin
  git reset --hard origin/main
}

# Setup a Herdr workspace for development work: an editor pane on the left and
# a command pane on the right, both starting in the worktree.
# Args: worktree_path, tab_name, right_pane_cmd
_herdr_setup_workspace() {
  local worktree_path="$1"
  local tab_name="$2"
  local right_pane_cmd="$3"

  echo "Creating Herdr workspace: $tab_name"
  local result root_pane right_pane
  result=$(herdr workspace create --cwd "$worktree_path" --label "$tab_name" --focus) || {
    echo "Error: Failed to create the Herdr workspace"
    return 1
  }

  root_pane=$(echo "$result" | jq -r '.result.root_pane.pane_id // empty')
  if [ -z "$root_pane" ]; then
    echo "Error: unexpected response from herdr"
    return 1
  fi

  right_pane=$(herdr pane split "$root_pane" --direction right --cwd "$worktree_path" --no-focus | jq -r '.result.pane.pane_id // empty')

  herdr pane run "$root_pane" "cd \"$worktree_path\" && e ."
  if [ -n "$right_pane" ]; then
    herdr pane run "$right_pane" "$right_pane_cmd"
  fi

  echo "Workspace ready!"
  echo "Left pane: editor | Right pane: $right_pane_cmd"
}

# Checkout GitHub PR branch
# Args: pr_url
_github_pr_checkout() {
  local pr_url="$1"

  echo "Checking out GitHub PR..."
  gh pr checkout "$pr_url"

  if [ $? -ne 0 ]; then
    echo "Error: Failed to checkout PR"
    return 1
  fi
}

# Main function: Start work on JIRA ticket or GitHub PR
# Args: input (JIRA ticket/URL or GitHub PR URL), keyword (optional)
jira_claude() {
  local input="$1"
  local keyword="${2:-}"

  if [ -z "$input" ]; then
    echo "Error: JIRA ticket, JIRA URL, GitHub PR URL, or pr-NNN required"
    echo "Usage: jira_claude <JIRA_NUMBER|JIRA_URL|GITHUB_PR_URL|pr-NNN> [keyword]"
    echo "Examples:"
    echo "  jira_claude PED-1234"
    echo "  jira_claude https://stay22.atlassian.net/browse/PED-1234"
    echo "  jira_claude https://github.com/owner/repo/pull/123"
    echo "  jira_claude pr-123"
    echo "  jira_claude PED-1234 my-work-namespace"
    return 1
  fi

  # Check if in git repository
  _git_check_repo || return 1

  # Get repository info
  local repo_info
  repo_info="$(_git_get_repo_info)"
  local repo_root
  repo_root="$(echo "$repo_info" | cut -d'|' -f1)"
  local repo_name
  repo_name="$(echo "$repo_info" | cut -d'|' -f2)"

  # Check if it's a GitHub PR URL or pr-NNN shorthand
  local is_pr=false
  local pr_ref="$input"

  if _is_github_pr_url "$input"; then
    is_pr=true
  elif echo "$input" | grep -qiE '^pr-[0-9]+$'; then
    is_pr=true
    pr_ref=$(echo "$input" | grep -oE '[0-9]+')
  fi

  if [ "$is_pr" = true ]; then
    echo "Detected GitHub PR"

    # Checkout the PR branch
    cd "$repo_root" || return 1
    _github_pr_checkout "$pr_ref" || return 1

    local branch_name
    branch_name="$(git branch --show-current)"
    local tab_name="${repo_name}:${branch_name}"

    if [ -n "$HERDR_ENV" ]; then
      # Setup a Herdr workspace with just the editor (no Claude)
      _herdr_setup_workspace "$repo_root" "$tab_name" "echo 'Ready to work on PR'"
    else
      echo "Opening editor..."
      nvim .
    fi

    return 0
  fi

  # Extract and validate JIRA ticket
  local ticket
  ticket="$(_extract_ticket "$input")"
  if [ -z "$ticket" ]; then
    echo "Error: Could not extract ticket from: $input"
    return 1
  fi

  echo "Extracted ticket: $ticket"
  _validate_jira_ticket "$ticket" || return 1

  # Build branch name and worktree path
  local branch_name="$ticket"
  if [ -n "$keyword" ]; then
    branch_name="${ticket}-${keyword}"
  fi

  local worktree_base="$HOME/worktrees/$repo_name"
  local worktree_path="$worktree_base/$branch_name"

  # Create worktree base directory
  mkdir -p "$worktree_base"

  # Check if worktree exists
  _worktree_check_exists "$worktree_path" "$branch_name" "$repo_root" || return 0

  # Create new worktree
  _worktree_create "$branch_name" "$worktree_path" || return 1

  # Build tab name with repo prefix
  local tab_name="${repo_name}:${branch_name}"

  # Build claude code prompt
  local cc_prompt="Please fetch the details for JIRA ticket ${ticket} and create a plan to implement it. If you see a devbox.json files, you might want to execute \`devbox shell\` before running any project related commands like using node, installing dependencies, etc"

  # Setup workspace
  if [ -n "$HERDR_ENV" ]; then
    _herdr_setup_workspace "$worktree_path" "$tab_name" "cc '$cc_prompt'"
  else
    echo "Not in a Herdr session."
    _worktree_init "$worktree_path" || return 1

    echo "Starting Claude Code to plan work for $ticket..."
    claude --permission-mode auto "$cc_prompt"
  fi
}
_set jc "jira_claude"

# Clean up all worktrees for current repository
worktree_delete_all() {
  # Check if in git repository
  _git_check_repo || return 1

  # Get repository info
  local repo_info
  repo_info="$(_git_get_repo_info)"
  local repo_root
  repo_root="$(echo "$repo_info" | cut -d'|' -f1)"
  local repo_name
  repo_name="$(echo "$repo_info" | cut -d'|' -f2)"
  # _git_check_repo passes in a bare repo, where --show-toplevel prints nothing:
  # an empty name would turn worktree_base into $HOME/worktrees/ and the cleanup
  # below would delete every repo's worktrees. Bail out instead.
  if [ -z "$repo_root" ] || [ -z "$repo_name" ] || [ "$repo_name" = "." ]; then
    echo "Error: cannot determine the repository name (bare repo?)"
    return 1
  fi
  local worktree_base="$HOME/worktrees/$repo_name"

  echo "Repository: $repo_name"
  echo "Worktree directory: $worktree_base"
  echo ""

  # List all worktrees for this repo
  echo "Current worktrees:"
  git worktree list

  echo ""
  printf "Do you want to remove all worktrees and update the main repo? [y/N] "
  read -r response

  if ! echo "$response" | grep -qE '^[yY]([eE][sS])?$'; then
    echo "Cancelled."
    return 0
  fi

  # Change to repo root
  cd "$repo_root" || return 1

  # Remove all worktrees except the main one
  echo "Removing worktrees..."
  git worktree list --porcelain | grep "^worktree" | awk '{print $2}' | while read -r worktree; do
    # Skip the main worktree (the repo root)
    if [ "$worktree" != "$repo_root" ]; then
      echo "Removing: $worktree"
      git worktree remove "$worktree" --force 2>/dev/null || true
    fi
  done

  # Clean up worktree directory if it exists. No sudo: $HOME/worktrees is
  # user-owned, and sudo here would only widen the blast radius of a bad path.
  if [ -d "$worktree_base" ]; then
    echo "Removing worktree directory: $worktree_base"
    rm -rf "$worktree_base"
  fi

  # Prune stale worktree references
  echo "Pruning stale worktree references..."
  git worktree prune

  # Delete all local branches that match JIRA ticket pattern (PROJECT-NUMBER)
  echo "Cleaning up JIRA ticket branches..."
  git branch | grep -E '^\s*[A-Z]+-[0-9]+' | xargs -r git branch -D 2>/dev/null || true

  # Update the main repository
  echo "Updating main repository..."
  git fetch --all --prune

  # If on main/master, reset to origin
  local current_branch
  current_branch="$(git branch --show-current)"
  if [ "$current_branch" = "main" ] || [ "$current_branch" = "master" ]; then
    echo "Resetting $current_branch to origin/$current_branch..."
    git reset --hard "origin/$current_branch"
  else
    echo "On branch $current_branch - not resetting (switch to main/master to reset)"
  fi

  echo ""
  echo "Cleanup complete!"
  echo "Remaining worktrees:"
  git worktree list
}
_set wtda "worktree_delete_all"

alias wtl='git worktree list'

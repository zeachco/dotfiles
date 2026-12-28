#!/usr/bin/env python3
"""The dotfiles_update guard (variants/shared/_update_sync.sh), pinned.

dotfiles_update_sync is the fetch + guard + reset half of dotfiles_update,
shared by the shared, rpi3 and termux profiles and by bin/dotfiles-update-cron
(the nightly work-agent task, which runs it with
DOTFILES_UPDATE_NONINTERACTIVE=1). The guard exists because
'git reset --hard origin/main' destroys local work: it must warn and stop
when the tree is dirty or has unpushed commits, and pass through when the
tree is clean. Non-interactive it must skip (rc 2) instead of prompting.

dotfiles_update_setup is the setup half (the sync, then the stacks wizard on a
setup run: --setup in the arguments or a missing profile.toml), shared by the
shared and termux profiles. It must run the wizard exactly when the run is a
setup run, export DOTFILES_SETUP=1 when it does (bin/pi-llm-source reads it),
and never run the wizard on a dirty tree the guard rejects.

Each test builds a temp "origin" (a bare repo) and a temp clone, points
DOT_DIR at the clone, sources the partial, and runs dotfiles_update_sync
or the cron script with stdin closed (the not-a-tty path, so the prompt
never blocks).
"""
import os
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PARTIAL = os.path.join(REPO, "variants", "shared", "_update_sync.sh")

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


def run(cmd, cwd=None, stdin=subprocess.DEVNULL):
    return subprocess.run(cmd, cwd=cwd, shell=isinstance(cmd, str),
                          stdin=stdin, capture_output=True, text=True)


def make_repo():
    """origin (bare) + clone with one commit on main. Returns (origin, clone)."""
    tmp = tempfile.mkdtemp(prefix="update-sync-test")
    origin = os.path.join(tmp, "origin.git")
    clone = os.path.join(tmp, "clone")
    run(["git", "init", "--bare", "-b", "main", origin])
    run(["git", "clone", origin, clone])
    run("git config user.email t@t && git config user.name t", cwd=clone)
    with open(os.path.join(clone, "file.txt"), "w") as f:
        f.write("hello\n")
    run("git add file.txt && git commit -m first", cwd=clone)
    run("git push origin main", cwd=clone)
    return tmp, origin, clone


def sync(clone, noninteractive=False):
    """Run dotfiles_update_sync in a shell with DOT_DIR set; return (rc, out)."""
    script = (
        f'DOT_DIR="{clone}"\n'
        + ('DOTFILES_UPDATE_NONINTERACTIVE=1\n' if noninteractive else '')
        + f'. "{PARTIAL}"\n'
        "dotfiles_update_sync\n"
    )
    p = subprocess.run(["bash", "-c", script], capture_output=True,
                       text=True, stdin=subprocess.DEVNULL, cwd=tempfile.gettempdir())
    return p.returncode, p.stdout + p.stderr


tmp, origin, clone = make_repo()

# 1. Clean tree at origin/main: the sync passes and the tree stays clean.
rc, out = sync(clone)
check("clean tree passes", rc == 0, f"rc={rc} out={out}")
check("clean tree stays at origin", run("git rev-parse HEAD", cwd=clone).stdout.strip()
      == run("git rev-parse main", cwd=origin).stdout.strip())

# 2. Dirty tree, not a tty: aborts, rc 1, the local change survives.
with open(os.path.join(clone, "file.txt"), "a") as f:
    f.write("local work\n")
rc, out = sync(clone)
check("dirty tree aborts", rc == 1, f"rc={rc}")
check("dirty tree warns", "will destroy" in out and "file.txt" in out, out)
check("dirty tree not reset", "local work" in open(os.path.join(clone, "file.txt")).read())

# 3. Unpushed commit, not a tty: aborts, the commit survives.
run("git checkout -- file.txt", cwd=clone)
run("git commit --allow-empty -m 'local commit'", cwd=clone)
rc, out = sync(clone)
check("unpushed commit aborts", rc == 1, f"rc={rc}")
check("unpushed commit named", "local commit" in out, out)
check("unpushed commit survives", "local commit" in run("git log --oneline", cwd=clone).stdout)

# 4. Untracked files never gate the update (they are safe under reset --hard).
run("git reset --hard origin/main", cwd=clone)
with open(os.path.join(clone, "untracked.txt"), "w") as f:
    f.write("not tracked\n")
rc, out = sync(clone)
check("untracked files do not gate", rc == 0, f"rc={rc} out={out}")
check("untracked file survives", os.path.exists(os.path.join(clone, "untracked.txt")))

# 5. The partial defines only the one function (no side effects on source).
grep = run(f"grep -c '^dotfiles_update_sync()' {PARTIAL}")
check("partial defines the function once", grep.stdout.strip() == "1", grep.stdout)

# --- non-interactive mode (the cron task's contract) -----------------------

run("git reset --hard origin/main", cwd=clone)

# 6. Non-interactive + dirty: skip with rc 2, the local change survives.
with open(os.path.join(clone, "file.txt"), "a") as f:
    f.write("night local work\n")
rc, out = sync(clone, noninteractive=True)
check("noninteractive dirty skips (rc 2)", rc == 2, f"rc={rc} out={out}")
check("noninteractive dirty says skip", "skipping" in out, out)
check("noninteractive dirty not reset",
      "night local work" in open(os.path.join(clone, "file.txt")).read())

# 7. Non-interactive + unpushed: skip with rc 2, the commit survives.
run("git checkout -- file.txt", cwd=clone)
run("git commit --allow-empty -m 'night local commit'", cwd=clone)
rc, out = sync(clone, noninteractive=True)
check("noninteractive unpushed skips (rc 2)", rc == 2, f"rc={rc} out={out}")
check("noninteractive unpushed survives",
      "night local commit" in run("git log --oneline", cwd=clone).stdout)

# 8. Non-interactive + clean: passes with rc 0 like the interactive path.
run("git reset --hard origin/main", cwd=clone)
rc, out = sync(clone, noninteractive=True)
check("noninteractive clean passes", rc == 0, f"rc={rc} out={out}")

# --- bin/dotfiles-update-cron end to end -----------------------------------

CRON = os.path.join(REPO, "bin", "dotfiles-update-cron")


def make_fake_home(marker_name):
    """A fake $HOME/dotfiles: clone of the origin, the real partial, and a
    stub setup.sh that touches marker_name. Returns (home, clone)."""
    home = tempfile.mkdtemp(prefix="update-sync-cron")
    fake = os.path.join(home, "dotfiles")
    run(["git", "clone", origin, fake])
    run("git config user.email t@t && git config user.name t", cwd=fake)
    os.makedirs(os.path.join(fake, "variants", "shared"), exist_ok=True)
    with open(PARTIAL) as src, open(os.path.join(fake, "variants", "shared", "_update_sync.sh"), "w") as dst:
        dst.write(src.read())
    marker = os.path.join(home, marker_name)
    with open(os.path.join(fake, "setup.sh"), "w") as f:
        f.write(f"#!/bin/sh\ntouch {marker}\n")
    run("git add -A && git commit -m 'partial + stub setup' && git push origin main", cwd=fake)
    return home, fake, marker


def run_cron(home):
    env = dict(os.environ, HOME=home)
    p = subprocess.run(["bash", CRON], env=env, capture_output=True,
                       text=True, stdin=subprocess.DEVNULL, cwd=home)
    return p.returncode, p.stdout + p.stderr


_push_count = [0]


def push_upstream():
    """Add one commit to origin from a second clone; the fake home is behind."""
    _push_count[0] += 1
    second = tempfile.mkdtemp(prefix="update-sync-second")
    work = os.path.join(second, "work")
    run(["git", "clone", origin, work])
    run("git config user.email t@t && git config user.name t", cwd=work)
    # Append, with unique content: a second call with identical content would
    # be an empty commit and origin would not move.
    with open(os.path.join(work, "new.txt"), "a") as f:
        f.write(f"upstream {_push_count[0]}\n")
    run("git add new.txt && git commit -m upstream && git push origin main", cwd=work)


# 9. Cron, up to date: skip without running setup.
home_a, fake_a, marker_a = make_fake_home("cron-a.marker")
rc, out = run_cron(home_a)
check("cron up to date exits 0", rc == 0, f"rc={rc} out={out}")
check("cron up to date says nothing to apply", "nothing to apply" in out, out)
check("cron up to date does not run setup", not os.path.exists(marker_a))

# 10. Cron, behind + clean: reset to origin and run setup (the marker).
push_upstream()
rc, out = run_cron(home_a)
check("cron behind exits 0", rc == 0, f"rc={rc} out={out}")
check("cron behind runs setup", os.path.exists(marker_a), out)
check("cron behind resets to origin", run("git rev-parse HEAD", cwd=fake_a).stdout.strip()
      == run("git rev-parse main", cwd=origin).stdout.strip())

# 11. Cron, behind + dirty: skip, no setup, the local change survives.
home_b, fake_b, marker_b = make_fake_home("cron-b.marker")
with open(os.path.join(fake_b, "file.txt"), "a") as f:
    f.write("cron local work\n")
push_upstream()
rc, out = run_cron(home_b)
check("cron dirty exits 0 (skip)", rc == 0, f"rc={rc} out={out}")
check("cron dirty says SKIP", "SKIP" in out, out)
check("cron dirty does not run setup", not os.path.exists(marker_b), out)
check("cron dirty keeps local work",
      "cron local work" in open(os.path.join(fake_b, "file.txt")).read())
check("cron dirty not reset", run("git status --porcelain", cwd=fake_b).stdout.strip() != "")

# 12. Cron, fetch fails (origin gone): a real error exits 1.
run(f"git remote set-url origin {os.path.join(tempfile.gettempdir(), 'no-such-origin.git')}",
    cwd=fake_b)
rc, out = run_cron(home_b)
check("cron fetch failure exits 1", rc == 1, f"rc={rc} out={out}")
check("cron fetch failure says so", "fetch failed" in out, out)

# --- dotfiles_update_setup (the setup half) ---------------------------------

def make_setup_repo():
    """origin + clone with a fake stacks wizard that records its call.
    Returns (tmp, origin, clone, marker)."""
    tmp, origin, clone = make_repo()
    os.makedirs(os.path.join(clone, "bin"))
    marker = os.path.join(tmp, "wizard.marker")
    with open(os.path.join(clone, "bin", "dotfiles-stack"), "w") as f:
        f.write(f"#!/bin/sh\necho wizard-ran >> {marker}\n")
    os.chmod(os.path.join(clone, "bin", "dotfiles-stack"), 0o755)
    run("git add -A && git commit -m 'fake wizard' && git push origin main", cwd=clone)
    return tmp, origin, clone, marker


def setup_half(clone, args=""):
    """Run dotfiles_update_setup in a shell with DOT_DIR set; return (rc, out).
    The shell exits with the function's status (a trailing printf alone would
    always exit 0 and hide an abort or a failing wizard)."""
    script = (
        f'DOT_DIR="{clone}"\n'
        f'. "{PARTIAL}"\n'
        f'dotfiles_update_setup {args}\n'
        'RC=$?\n'
        'printf "rc=%s setup=%s\\n" "$RC" "${DOTFILES_SETUP:-unset}"\n'
        'exit $RC\n'
    )
    p = subprocess.run(["bash", "-c", script], capture_output=True,
                       text=True, stdin=subprocess.DEVNULL, cwd=tempfile.gettempdir())
    return p.returncode, p.stdout + p.stderr


# 13. First run (no profile.toml), no args: the wizard runs, setup mode on.
tmp_s, origin_s, clone_s, marker_s = make_setup_repo()
rc, out = setup_half(clone_s)
check("first run runs the wizard", os.path.exists(marker_s), out)
check("first run sets setup mode", "setup=1" in out, out)
check("first run exits 0", rc == 0, f"rc={rc} out={out}")

# 14. Configured box, no args: no wizard, setup mode off.
run("git reset --hard origin/main", cwd=clone_s)
os.remove(marker_s)
open(os.path.join(clone_s, "profile.toml"), "w").close()
run("git add -A && git commit -m 'configured' && git push origin main", cwd=clone_s)
rc, out = setup_half(clone_s)
check("configured box skips the wizard", not os.path.exists(marker_s), out)
check("configured box leaves setup mode unset", "setup=unset" in out, out)

# 15. Configured box, --setup: the wizard runs again.
rc, out = setup_half(clone_s, args="--setup")
check("--setup runs the wizard", os.path.exists(marker_s), out)
check("--setup sets setup mode", "setup=1" in out, out)

# 16. Dirty tree: the guard rejects the update before the wizard runs.
run("git reset --hard origin/main", cwd=clone_s)
os.remove(marker_s)
with open(os.path.join(clone_s, "file.txt"), "a") as f:
    f.write("local work\n")
rc, out = setup_half(clone_s)
check("dirty tree aborts before the wizard", rc == 1 and not os.path.exists(marker_s),
      f"rc={rc} out={out}")
check("dirty tree keeps local work",
      "local work" in open(os.path.join(clone_s, "file.txt")).read())

# 17. The wizard failing fails the update (setup never reports false success).
run("git checkout -- file.txt", cwd=clone_s)
run("git reset --hard origin/main", cwd=clone_s)
with open(os.path.join(clone_s, "bin", "dotfiles-stack"), "w") as f:
    f.write("#!/bin/sh\nexit 1\n")
run("git add -A && git commit -m 'failing wizard' && git push origin main", cwd=clone_s)
rc, out = setup_half(clone_s, args="--setup")
check("a failed wizard fails the update", rc == 1, f"rc={rc} out={out}")

# 18. Structural: one definition, both stack-carrying profiles use it.
partial_src = open(PARTIAL).read()
check("partial defines the setup half once",
      partial_src.count("dotfiles_update_setup()") == 1, partial_src.count("dotfiles_update_setup()"))
for name in ("shared", "termux"):
    prof = open(os.path.join(REPO, "variants", name, "profile.sh")).read()
    check(f"{name} sources the partial", "_update_sync.sh" in prof)
    check(f"{name} does not carry its own wizard call",
          "bin/dotfiles-stack setup" not in prof, prof)
rpi3 = open(os.path.join(REPO, "variants", "rpi3", "profile.sh")).read()
check("rpi3 keeps its no-wizard update", "dotfiles_update_setup" not in rpi3
      and "dotfiles_update_sync" in rpi3, rpi3)

print(f"\n{'FAILURES: %d' % failures if failures else 'all checks passed'}")
sys.exit(1 if failures else 0)

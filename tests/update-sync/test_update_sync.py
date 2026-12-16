#!/usr/bin/env python3
"""The dotfiles_update guard (variants/shared/_update_sync.sh), pinned.

dotfiles_update_sync is the fetch + guard + reset half of dotfiles_update,
shared by the shared, rpi3 and termux profiles. The guard exists because
'git reset --hard origin/main' destroys local work: it must warn and stop
when the tree is dirty or has unpushed commits, and pass through when the
tree is clean.

Each test builds a temp "origin" (a bare repo) and a temp clone, points
DOT_DIR at the clone, sources the partial, and runs dotfiles_update_sync
with stdin closed (the not-a-tty path, so the prompt never blocks).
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


def sync(clone):
    """Run dotfiles_update_sync in a shell with DOT_DIR set; return (rc, out)."""
    script = (
        f'DOT_DIR="{clone}"\n'
        f'. "{PARTIAL}"\n'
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

print(f"\n{'FAILURES: %d' % failures if failures else 'all checks passed'}")
sys.exit(1 if failures else 0)
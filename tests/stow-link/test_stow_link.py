#!/usr/bin/env python3
"""stow_link conflict cleanup: the full target path, spaces included.

stow_link (utils.sh) runs `stow --simulate` first, parses the conflict lines
and deletes the plain files that would block the real stow. The parse mirrors
stow's three conflict messages (Stow.pm). This suite runs the real stow_link
against a fake `stow` that reports the three message shapes with paths that
contain spaces, plus a message shape stow_link deliberately does NOT act on.

Pinned contract:
1. Every reported conflict target is deleted, even when its path has spaces.
2. A target path that is only a truncation of a reported one survives (the
   old `[^ ]*` captures stopped at the first space; a decoy at the truncated
   path proves nothing else got deleted).
3. "cannot stow non-directory ... over existing directory target ..." is NOT
   captured: a user directory is never removed to force a stow.
"""
import os
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
UTILS = os.path.join(REPO, "utils.sh")

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


# The three conflict lines stow_link must act on, in stow's own wording
# (Stow.pm lines 546/592/645), with space-containing paths. The fourth line
# is the directory-target message stow_link must leave alone (Stow.pm:612).
CONFLICT_LINES = [
    "  * cannot stow ../configs/pkg/.config/My App over existing target "
    ".config/My App since neither a link nor a directory and --adopt not specified",
    "  * existing target is not owned by stow: .config/Plain File",
    "  * existing target is stowed to a different package: .config/Linked File "
    "=> ../otherpkg/.config/Linked File",
    "  * cannot stow non-directory ../configs/pkg/x over existing directory "
    "target .config/DirTarget",
]

root = tempfile.mkdtemp(prefix="stow-link-test")
home = os.path.join(root, "home")
dot_dir = os.path.join(home, "dotfiles")  # utils.sh sets DOT_DIR="$HOME/dotfiles"
fake_bin = os.path.join(root, "bin")
stow_log = os.path.join(root, "stow-calls.log")
conflicts_file = os.path.join(root, "conflict-lines.txt")

os.makedirs(fake_bin)
os.makedirs(os.path.join(dot_dir, "configs"))
os.makedirs(os.path.join(dot_dir, "themes", "catppuccin-latte"))
os.makedirs(os.path.join(home, ".config"))

# Conflicts to clean: a plain file, another plain file, a symlink.
conflicts = {
    os.path.join(home, ".config", "My App"): "file",
    os.path.join(home, ".config", "Plain File"): "file",
    os.path.join(home, ".config", "Linked File"): "link",
}
for path, kind in conflicts.items():
    if kind == "file":
        with open(path, "w") as f:
            f.write("conflict\n")
    else:
        os.symlink("/nonexistent/target", path)

# Decoys: exact truncations of the conflict paths at the first space, plus a
# directory that only the non-captured message shape mentions. None may be
# touched.
decoys = {
    os.path.join(home, ".config", "My"): "file",
    os.path.join(home, ".config", "Plain"): "file",
    os.path.join(home, ".config", "Linked"): "file",
    os.path.join(home, ".config", "DirTarget"): "dir",
}
for path, kind in decoys.items():
    if kind == "file":
        with open(path, "w") as f:
            f.write("decoy\n")
    else:
        os.makedirs(path)
        with open(os.path.join(path, "keep.me"), "w") as f:
            f.write("decoy\n")

# The fake stow: on --simulate it prints the conflict lines and fails like the
# real one; otherwise it succeeds. Every invocation is logged.
with open(conflicts_file, "w") as f:
    f.write("\n".join(CONFLICT_LINES) + "\n")

stow = os.path.join(fake_bin, "stow")
with open(stow, "w") as f:
    f.write("#!/bin/sh\n")
    f.write(f'echo "$@" >> {shlex.quote(stow_log)}\n')
    f.write('case "$*" in\n')
    f.write("  *--simulate*)\n")
    f.write(f"    cat {shlex.quote(conflicts_file)}\n")
    f.write("    exit 1\n")
    f.write("    ;;\nesac\n")
    f.write("exit 0\n")
os.chmod(stow, stat.S_IRWXU)

env = dict(os.environ)
env["HOME"] = home
env["PATH"] = fake_bin + os.pathsep + "/usr/bin:/bin"
env["SHELL"] = "/bin/bash"

proc = subprocess.run(
    ["bash", "-c", f'. "{UTILS}" && stow_link pkg'],
    capture_output=True, text=True, env=env, stdin=subprocess.DEVNULL,
)
check("stow_link exits 0", proc.returncode == 0, f"rc={proc.returncode} {proc.stderr}")

with open(stow_log) as f:
    calls = f.read().splitlines()
check("stow_link simulated first", calls and "--simulate" in calls[0], str(calls))
check("stow_link stowed after", calls and "--simulate" not in calls[-1], str(calls))

for path in conflicts:
    check(f"conflict removed: {os.path.basename(path)}", not os.path.lexists(path))
for path, kind in decoys.items():
    name = os.path.basename(path)
    if kind == "dir":
        kept = os.path.isfile(os.path.join(path, "keep.me"))
        check(f"decoy directory untouched: {name}", kept)
    else:
        check(f"decoy survives: {name}", os.path.isfile(path))

shutil.rmtree(root, ignore_errors=True)

if failures:
    print(f"stow-link: {failures} failure(s)")
    sys.exit(1)
print("stow-link: all checks passed")
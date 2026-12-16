#!/usr/bin/env python3
"""The git-alias partial (variants/shared/_git_aliases.sh), pinned.

use / _set / gcommits and the common git aliases were carried by three
profiles (shared, termux, rpi3) until the extraction, and the copies had
drifted: termux's _set left the alias name unquoted, two gcommits copies
passed $1 unquoted, and gd was missing from the shared profile. Pinned here:
the helpers and the common alias set exist exactly once, every profile that
needs them sources the partial, the variant-specific aliases stayed in their
profiles, the rho alias keeps $(git branch --show-current) for call time, and
gcommits works with and without an argument in a real temp repo.

Each functional test sources the partial in a bash subprocess; the gcommits
test runs in a temp git repo so nothing real is touched.
"""
import os
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PARTIAL = os.path.join(REPO, "variants", "shared", "_git_aliases.sh")
PROFILES = {
    "shared": os.path.join(REPO, "variants", "shared", "profile.sh"),
    "termux": os.path.join(REPO, "variants", "termux", "profile.sh"),
    "rpi3": os.path.join(REPO, "variants", "rpi3", "profile.sh"),
}

# The alias set every profile carried before the extraction.
COMMON_ALIASES = [
    "gba", "gaa", "gd", "gs", "gco", "gcp", "gci", "gcia", "grb",
    "gp", "gpp", "gfa", "gfu", "grh", "rho", "gl", "gpft",
]

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


def run(cmd, cwd=None):
    return subprocess.run(cmd, cwd=cwd, shell=isinstance(cmd, str),
                          capture_output=True, text=True)


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


# --- structure: one definition, every profile sources it -------------------

partial_src = read(PARTIAL)
for helper in ("use() {", "_set() {", "gcommits() {"):
    check(f"partial defines {helper.rstrip('() {')}", helper in partial_src)

for name, path in PROFILES.items():
    src = read(path)
    check(f"{name} sources the partial",
          '_git_aliases.sh" ] && .' in src)
    for helper in ("gcommits() {", "use() {", "_set() {"):
        check(f"{name} does not redefine {helper.rstrip('() {')}",
              helper not in src)

# The whole repo defines each helper exactly once (the partial).
for helper in ("gcommits() {", "use() {", "_set() {"):
    hits = []
    # Shell files only (every profile and partial is *.sh); tests/ quotes the
    # helper strings as test data, so it is out of the sweep.
    # --others: the partial is untracked until this change is committed.
    tracked = run("git ls-files --cached --others --exclude-standard '*.sh'",
                  cwd=REPO).stdout.splitlines()
    for rel in tracked:
        if rel.startswith("tests/"):
            continue
        p = os.path.join(REPO, rel)
        try:
            if helper in read(p):
                hits.append(rel)
        except (UnicodeDecodeError, OSError):
            pass
    check(f"{helper.rstrip('() {')} defined once in the repo",
          hits == ["variants/shared/_git_aliases.sh"], str(hits))

# --- structure: variant-specific aliases stayed put ------------------------

check("shared keeps gpaa/gph/gmf/rhu/gmt/shipit",
      all(f'_set {a} ' in read(PROFILES["shared"])
          for a in ("gpaa", "gph", "gmf", "rhu", "gmt", "shipit")))
check("termux keeps gpaa/grbi/rhu/gmt/pr",
      all(f'_set {a} ' in read(PROFILES["termux"])
          for a in ("gpaa", "grbi", "rhu", "gmt", "pr")))
check("rpi3 keeps lt/lg/oo",
      all(f'_set {a} ' in read(PROFILES["rpi3"])
          for a in ("lt", "lg", "oo")))

# --- functional: the partial defines the full common set ------------------

listed = run(f'. "{PARTIAL}" >/dev/null 2>&1; '
             + " ".join(f'alias {a}' for a in COMMON_ALIASES)).stdout
missing = [a for a in COMMON_ALIASES
           if f"{a}='use '" not in listed and f"{a}=" not in listed]
check("all common aliases defined", not missing, str(missing))

# rho must keep the command substitution for call time, not expand it now.
rho = run(f'. "{PARTIAL}" >/dev/null 2>&1; alias rho').stdout
check("rho keeps $(git branch --show-current) unexpanded",
      "git branch --show-current" in rho and "origin/$(" in rho, rho.strip())

# _set quotes the alias name: an alias body with spaces survives as one unit.
out = run(f'. "{PARTIAL}" >/dev/null 2>&1; _set mytest "echo hi there"; alias mytest').stdout
check("_set produces a use-printing alias",
      out.startswith("mytest=") and "use " in out and "echo hi there" in out,
      out.strip())

# --- functional: gcommits in a temp repo ----------------------------------

tmp = tempfile.mkdtemp(prefix="git-aliases-test")
run(["git", "init", "-b", "main", tmp])
run("git config user.email t@t && git config user.name t", cwd=tmp)
for i in range(3):
    with open(os.path.join(tmp, f"f{i}.txt"), "w") as f:
        f.write("x\n")
    run("git add -A && git commit -m msg" + str(i), cwd=tmp)

head = run("git rev-parse HEAD", cwd=tmp).stdout.strip()
noarg = run(f'. "{PARTIAL}" >/dev/null 2>&1; gcommits', cwd=tmp).stdout
check("gcommits (no arg) shows the last 20 in short form",
      head[:7] in noarg and "msg2" in noarg, noarg.strip()[:80])
onearg = run(f'. "{PARTIAL}" >/dev/null 2>&1; gcommits 1', cwd=tmp).stdout
check("gcommits 1 prints exactly one full hash",
      onearg.strip() == head, onearg.strip())
two = run(f'. "{PARTIAL}" >/dev/null 2>&1; gcommits 2', cwd=tmp).stdout
check("gcommits 2 prints two full hashes",
      len(two.strip().splitlines()) == 2, two.strip())

print()
if failures:
    print(f"{failures} FAILURE(S)")
    sys.exit(1)
print("all checks passed")
"""Print the `cargo test` target flags of one share of the workspace's tests.

usage: test-share.py SHARE/SHARES, for example 2/3

Every test file is in exactly one share. The first also has the unit tests and, in ci.yml,
the lints, the documentation tests and the terminal rig. A new test file needs no change here.
"""

import json
import subprocess
import sys

# Seconds on GitHub's macOS runner, to keep the shares even. Being out of date only makes
# one share slower than another.
SECONDS = {
    "resume": 241, "landing": 179, "bash": 131, "land": 122, "queue": 111, "delegation": 96,
    "takeover": 87, "reconcile": 83, "supervisor": 79, "end_run": 65, "review": 62,
    "headless": 52, "sidekick": 40, "approvals": 38, "lead_loop": 38, "evaluate": 32,
    "folder_edits": 30, "plan_access": 27, "gates": 21, "critic": 20, "scout": 19,
    "skills": 18, "runner": 17, "setup": 17,
}  # fmt: skip
OTHER = 5
# What the first share does besides test files.
FIRST = 640


def shares(names, count):
    found = [["--lib", "--bins", "--examples"]] + [[] for _ in range(count - 1)]
    load = [FIRST] + [0] * (count - 1)
    for name in sorted(names, key=lambda n: (-SECONDS.get(n, OTHER), n)):
        least = load.index(min(load))
        load[least] += SECONDS.get(name, OTHER)
        found[least] += ["--test", name]
    return found


def main():
    share, count = map(int, sys.argv[1].split("/"))
    if not 1 <= share <= count:
        sys.exit(f"no share {share} of {count}")
    command = ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"]
    packages = json.loads(subprocess.check_output(command))["packages"]
    # Like a plain `cargo test`, leave out what needs a feature. Files of one name in two
    # crates go together, because the flag names both.
    names = {
        target["name"]
        for package in packages
        for target in package["targets"]
        if target["kind"] == ["test"] and target["test"] and not target.get("required-features")
    }
    print(*shares(names, count)[share - 1])


main()

#!/usr/bin/env python3
"""Write Docker's default seccomp profile plus one rule that lets bubblewrap
create its namespaces. Usage: docker-seccomp-bwrap.py DEFAULT_JSON OUT_JSON

DEFAULT_JSON is seccomp/default.json from https://github.com/moby/profiles
(the spike used commit 6049e4005875). Use the result with
`docker run --security-opt seccomp=OUT_JSON`.
"""
import json
import sys

profile = json.load(open(sys.argv[1]))
profile["syscalls"].insert(0, {
    "names": ["clone", "clone3", "unshare", "mount", "umount2", "pivot_root"],
    "action": "SCMP_ACT_ALLOW",
    "comment": "let bubblewrap create its namespaces",
})
json.dump(profile, open(sys.argv[2], "w"), indent=1)

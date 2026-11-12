#!/usr/bin/env python3
"""Summarize measure.py output: medians per (repo, method). Usage: summarize.py FILE.jsonl..."""

import collections
import json
import statistics
import sys

rows = [json.loads(line) for f in sys.argv[1:] for line in open(f) if line.startswith("{")]
groups = collections.defaultdict(list)
for r in rows:
    groups[(r["kind"], r["repo"], r.get("method", ""))].append(r)

for (kind, repo, method), rs in groups.items():
    keys = [k for k, v in rs[0].items() if isinstance(v, (int, float)) and k != "rep"]
    med = {k: round(statistics.median(r[k] for r in rs), 3) for k in keys}
    print(f"{kind:22} {repo:6} {method:15} n={len(rs)} " + " ".join(f"{k}={v}" for k, v in med.items()))

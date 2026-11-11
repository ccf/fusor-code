"""Draws the M0 sample: 30 SWE-bench Verified instances, spread across repositories and
the first three difficulty bands, with a fixed seed.

Run it from the repository root with a Python that has the `datasets` package (the
swebench==5.0.2 venv has it):

    python3 evals/sample/draw.py

It writes evals/sample/tasks.jsonl and evals/sample/selection.csv. The same seed, dataset
revision and quotas always give the same sample, in the same order.
"""

import csv
import json
import random
import sys
from collections import Counter
from pathlib import Path

from datasets import load_dataset

SEED = 20261111
DATASET = "SWE-bench/SWE-bench_Verified"
# The dataset revision the sample was drawn from, so a later upload cannot change it.
REVISION = "78f471bf655a3137b2e8a75af1501690ec009ec3"
# Tasks per difficulty band. The two short bands are roughly in the dataset's proportion
# (194 and 261 of 500); the 1-4 hour band (42 of 500) is raised to 5 so it is seen at all.
# The >4 hour band (3 of 500) is left out.
QUOTAS = {"<15 min fix": 11, "15 min - 1 hour": 14, "1-4 hours": 5}

OUT = Path(__file__).resolve().parent


def select(rows, rng):
    """Picks each band's quota, one instance at a time, from the repository picked least
    so far across all bands (ties broken by a seeded shuffle), at random within it."""
    picked = []
    per_repo = Counter()
    repos = sorted({r["repo"] for r in rows})
    rng.shuffle(repos)
    tiebreak = {repo: i for i, repo in enumerate(repos)}
    for band, quota in QUOTAS.items():
        pool = {}
        for r in sorted(rows, key=lambda r: r["instance_id"]):
            if r["difficulty"] == band:
                pool.setdefault(r["repo"], []).append(r)
        for candidates in pool.values():
            rng.shuffle(candidates)
        chosen = []
        for _ in range(quota):
            open_repos = [repo for repo in pool if pool[repo]]
            if not open_repos:
                sys.exit(f"band {band!r} has fewer than {quota} instances")
            repo = min(open_repos, key=lambda repo: (per_repo[repo], tiebreak[repo]))
            chosen.append(pool[repo].pop())
            per_repo[repo] += 1
        picked.append(chosen)
    # Interleave the bands, so any prefix of the manifest (a dry run's --limit) mixes them.
    order = []
    for i in range(max(len(c) for c in picked)):
        order.extend(c[i] for c in picked if i < len(c))
    return order


def main():
    rows = load_dataset(DATASET, split="test", revision=REVISION)
    sample = select(list(rows), random.Random(SEED))
    with open(OUT / "tasks.jsonl", "w") as f:
        for r in sample:
            line = {
                "id": r["instance_id"],
                "source": "SWE-bench Verified",
                "licence": "MIT",
                "runtime": {
                    "swebench": {
                        "dataset": DATASET,
                        "instance_id": r["instance_id"],
                        "image": r["image"],
                    }
                },
            }
            f.write(json.dumps(line) + "\n")
    with open(OUT / "selection.csv", "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["instance_id", "repo", "difficulty"])
        for r in sample:
            w.writerow([r["instance_id"], r["repo"], r["difficulty"]])
    print(f"{len(sample)} tasks, seed {SEED}, {DATASET}@{REVISION[:12]}")
    print(Counter(r["difficulty"] for r in sample))
    print(Counter(r["repo"] for r in sample))


if __name__ == "__main__":
    main()

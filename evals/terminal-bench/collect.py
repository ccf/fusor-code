"""Summarize one finished Harbor job. The table goes to stderr and JSON to stdout.

    python3 evals/terminal-bench/collect.py 'jobs/<job>' > summary.json

Each graded attempt counts once, including repeats and unsuccessful runs.
"""

import argparse
import json
import math
import sys
from collections import Counter, defaultdict
from decimal import Decimal, InvalidOperation
from pathlib import Path
from textwrap import fill


def read_trial(trial):
    """Assumed Harbor layout, to check on the first run.

    Each immediate subdirectory is a trial. logs_dir is its agent/ directory.
    The verifier gives a binary reward in the trial's own result.json.
    """
    run = json.loads((trial / "agent/fusor-run.json").read_text())
    result = json.loads((trial / "result.json").read_text())
    reward = result["verifier_result"]["rewards"]["reward"]
    if type(reward) not in (int, float) or reward not in (0, 1):
        raise ValueError("missing or non-binary reward")
    run["passed"] = reward == 1
    return run


def amount(value):
    number = Decimal(str(value))
    if not math.isfinite(number) or number < 0:
        raise ValueError("invalid cost or time")
    return number


def sum_counts(counts):
    """Sum complete series only. Some releases may lack counts by task kind."""
    totals = {}
    for name in sorted(set().union(*counts)):
        values = [c.get(name) for c in counts]
        if any(isinstance(v, dict) for v in values):
            totals[name] = sum_counts([v if isinstance(v, dict) else {} for v in values])
        elif all(type(v) is int and v >= 0 for v in values):
            totals[name] = sum(values)
        else:
            totals[name] = None
    return totals or None


def summarize(runs):
    attempted = len(runs)
    passed = sum(r["passed"] for r in runs)
    unknown = sum(r["cost_usd"] is None for r in runs)
    total = None if unknown else sum(r["cost_usd"] for r in runs)
    enabled = Counter(on=0, off=0, unknown=0)
    for r in runs:
        status = r.get("delegation")
        state = status.partition(":")[0] if status else "unknown"
        enabled[state if state in enabled else "unknown"] += 1

    return {
        "configuration": runs[0]["configuration"],
        "attempted": attempted,
        "passed": passed,
        "pass_rate": passed / attempted,
        "total_cost_usd": float(total) if total is not None else None,
        "mean_cost_usd": float(total / attempted) if total is not None else None,
        "unknown_cost_rows": unknown,
        "mean_wall_clock_s": float(sum(r["wall_clock_s"] for r in runs) / attempted),
        "exit_codes": Counter(str(r["exit_code"]) for r in runs),
        "delegation_runs": enabled,
        "delegation_counts": sum_counts([r.get("delegation_counts") or {} for r in runs]),
    }


def collect(job):
    groups = defaultdict(list)
    skipped = 0
    for trial in sorted(job.iterdir()):
        if not trial.is_dir():
            continue
        try:
            run = read_trial(trial)
            config = run["configuration"]
            if not isinstance(config["lead"], str) or not config["lead"]:
                raise ValueError("missing lead")
            if type(run["exit_code"]) is not int:
                raise ValueError("missing exit code")
            if not isinstance(run.get("delegation") or "", str):
                raise ValueError("invalid delegation status")
            if not isinstance(run.get("delegation_counts") or {}, dict):
                raise ValueError("invalid delegation counts")
            run["wall_clock_s"] = amount(run["wall_clock_s"])
            if run["cost_usd"] is not None:
                run["cost_usd"] = amount(run["cost_usd"])
            # Keep the full archive digest and the binary's version in the key.
            groups[json.dumps(config, sort_keys=True, allow_nan=False)].append(run)
        except (OSError, KeyError, TypeError, ValueError, InvalidOperation):
            skipped += 1
    return {
        "configurations": [summarize(runs) for runs in groups.values()],
        "skipped": skipped,
    }


def print_table(summary):
    def show(value):
        if isinstance(value, dict):
            return "{" + ", ".join(f"{key}={show(val)}" for key, val in value.items()) + "}"
        if isinstance(value, float):
            return f"{value:.6g}"
        return "?" if value is None else str(value)

    columns = {
        "attempted": "Tried",
        "passed": "Passed",
        "mean_cost_usd": "Mean $",
        "total_cost_usd": "Total $",
        "mean_wall_clock_s": "Mean s",
        "exit_codes": "Exits",
        "delegation_runs": "Delegation",
    }
    rows = [["Config", "Archive", *columns.values()]]
    for i, row in enumerate(summary["configurations"], 1):
        digest = row["configuration"].get("archive_sha256")
        rows.append([str(i), show(digest)[:12], *(show(row[key]) for key in columns)])
    widths = [max(map(len, column)) for column in zip(*rows)]
    for row in rows:
        print(
            "  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip(),
            file=sys.stderr,
        )
    for i, row in enumerate(summary["configurations"], 1):
        config = {k: v for k, v in row["configuration"].items() if v is not None}
        version = config.pop("fusor_version", None)
        digest = config.pop("archive_sha256", None)
        for label, fields in [
            (f"Config {i}", config),
            ("  Build", version),
            ("  SHA256", digest),
            ("  Counts", row["delegation_counts"]),
        ]:
            print(
                fill(
                    f"{label}  {show(fields)}",
                    width=96,
                    subsequent_indent="          ",
                    break_on_hyphens=False,
                ),
                file=sys.stderr,
            )
    print(
        f"Skipped {summary['skipped']} incomplete or unreadable trials.",
        file=sys.stderr,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", type=Path)
    job = parser.parse_args().job
    if not job.is_dir():
        parser.error("expected a job directory")
    summary = collect(job)
    print_table(summary)
    print(json.dumps(summary, indent=2, allow_nan=False))

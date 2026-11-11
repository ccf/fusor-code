"""Tallies what a fusor-eval run's logs show beyond results.jsonl: tool calls and
permission denials, patches that touch test files, and the run's start, end and grading
time. Prints JSON.

    python3 evals/tally.py evals/results/2026-11-11-lead-only > .../tally.json

It reads, under the run directory: logs/<task>/fusor-home/sessions/*/log.jsonl (each
session's event log), logs/<task>/model.patch, logs/harness.log, summary.json and the
harness report `fusor-<arm>.fusor-eval-<arm>-<timestamp>.json`, whose name holds the run's
start time.

Counts come from the event stream only: a tool call is a `tool_call` event and a denial is
a `tool_result` event whose content starts "permission denied". The same result is also
logged inside the next `history_message`, which is not counted again.
"""

import json
import re
import sys
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

# A path counts as a test file when a directory in it is `test` or `tests`, or its file
# name starts with `test_` or ends with `_test.py` or `tests.py`.
TEST_PATH = re.compile(r"(^|/)tests?/|(^|/)test_[^/]*$|_test\.py$|(^|/)tests\.py$")


def first_word(command):
    """The command's first word, after any leading VAR=value assignments."""
    words = command.split()
    while words and re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", words[0]):
        words = words[1:]
    return words[0] if words else ""


def tally_sessions(logs):
    calls, denied = {}, []
    per_task = {}
    for log in sorted(logs.glob("*/fusor-home/sessions/*/log.jsonl")):
        task = log.parts[-5]
        n_calls = n_denied = 0
        for line in log.read_text().splitlines():
            event = json.loads(line)["event"]
            if event["type"] == "tool_call":
                calls[event["id"]] = event
                n_calls += 1
            elif event["type"] == "tool_result":
                content = event.get("content")
                if isinstance(content, str) and content.startswith("permission denied"):
                    denied.append(event["id"])
                    n_denied += 1
        per_task[task] = {"tool_calls": n_calls, "denied": n_denied}
    by_kind = Counter()
    for call_id in denied:
        call = calls[call_id]
        if call["name"] == "Bash":
            by_kind["Bash: " + first_word(call["input"].get("command", ""))] += 1
        else:
            by_kind[call["name"]] += 1
    return {
        "tool_calls": len(calls),
        "denied": len(denied),
        "sessions": len(per_task),
        "sessions_with_denials": sum(1 for t in per_task.values() if t["denied"]),
        "denied_by_kind": dict(by_kind.most_common()),
        "per_task": per_task,
    }


def tally_patches(logs):
    touching = []
    for patch in sorted(logs.glob("*/model.patch")):
        paths = re.findall(r"^\+\+\+ b/(.+)$", patch.read_text(errors="replace"), re.M)
        if any(TEST_PATH.search(p) for p in paths):
            touching.append(patch.parent.name)
    return {"patches": len(list(logs.glob("*/model.patch"))),
            "touching_test_files": len(touching), "tasks": touching}


def tally_times(run):
    report = next(run.glob("fusor-*.fusor-eval-*.json"))
    stamp = re.search(r"(\d{8}t\d{6}z)\.json$", report.name).group(1)
    start = datetime.strptime(stamp, "%Y%m%dt%H%M%Sz").replace(tzinfo=timezone.utc)
    end = datetime.fromisoformat(json.loads((run / "summary.json").read_text())["as_of"]
                                 .replace("Z", "+00:00"))
    # The harness's progress bar: the last "[mm:ss<" is the elapsed grading time.
    bars = re.findall(r"\[(\d+):(\d\d)<", (run / "logs" / "harness.log").read_text())
    grading_s = int(bars[-1][0]) * 60 + int(bars[-1][1]) if bars else None
    rows = [json.loads(l) for l in (run / "results.jsonl").read_text().splitlines()]
    return {
        "start": start.isoformat().replace("+00:00", "Z"),
        "end": end.isoformat().replace("+00:00", "Z"),
        "run_s": round((end - start).total_seconds()),
        "agents_s": round(sum(r["wall_clock_s"] or 0 for r in rows)),
        "grading_s": grading_s,
    }


def main():
    run = Path(sys.argv[1])
    logs = run / "logs"
    out = {"run": run.name, "permissions": tally_sessions(logs),
           "test_edits": tally_patches(logs), "times": tally_times(run)}
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()

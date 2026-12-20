import json
import subprocess
import sys
from pathlib import Path


COLLECT = Path(__file__).resolve().parents[1] / "collect.py"
PAIR = {
    "lead": "anthropic:claude-opus-5-5",
    "sidekick": "openai:gpt-6-luna",
    "critic": None,
    "effort": "high",
    "version": "0.1.0",
    "max_budget_usd": 2,
}


def trial(job, name, reward, **changes):
    directory = job / name
    (directory / "agent").mkdir(parents=True)
    run = {
        "configuration": PAIR,
        "exit_code": 0,
        "cost_usd": "0.10",
        "wall_clock_s": 5,
        "delegation": "on",
        "delegation_counts": {"child_sessions": 2, "router_overrides": 1},
        **changes,
    }
    (directory / "agent/fusor-run.json").write_text(json.dumps(run))
    result = {"verifier_result": {"rewards": {"reward": reward}}}
    (directory / "result.json").write_text(json.dumps(result))
    return directory


def collect(job):
    result = subprocess.run(
        [sys.executable, COLLECT, job], check=True, capture_output=True, text=True
    )
    return json.loads(result.stdout), result.stderr


def test_groups_by_configuration_and_uses_the_grader_even_at_a_limit(tmp_path):
    trial(tmp_path, "first", 0)
    trial(
        tmp_path,
        "repeat",
        1.0,
        exit_code=5,
        cost_usd=0.2,
        wall_clock_s=9,
        delegation="off: not a git repository",
        delegation_counts={"child_sessions": 0, "router_overrides": None},
    )
    trial(
        tmp_path,
        "solo",
        0,
        configuration={**PAIR, "sidekick": None},
        exit_code=1,
        delegation="off: --no-delegate",
        cost_usd=1,
    )
    summary, table = collect(tmp_path)
    assert summary["skipped"] == 0
    assert len(summary["configurations"]) == 2
    by_sidekick = {c["configuration"]["sidekick"]: c for c in summary["configurations"]}
    assert by_sidekick[None]["total_cost_usd"] == 1
    pair = by_sidekick[PAIR["sidekick"]]
    assert pair["attempted"] == 2
    assert pair["passed"] == 1
    assert pair["pass_rate"] == 0.5
    assert pair["mean_cost_usd"] == 0.15
    assert pair["total_cost_usd"] == 0.30
    assert pair["mean_wall_clock_s"] == 7
    assert pair["exit_codes"] == {"0": 1, "5": 1}
    assert pair["delegation_runs"] == {"on": 1, "off": 1, "unknown": 0}
    assert pair["delegation_counts"] == {"child_sessions": 2, "router_overrides": None}
    assert PAIR["sidekick"] in table and "child_sessions" in table
    assert max(map(len, table.splitlines())) <= 100


def test_skips_partial_trials_and_keeps_unknown_spend_unknown(tmp_path):
    (tmp_path / "result.json").write_text("{}")  # Job summary, not a trial.
    (tmp_path / "empty").mkdir()
    (trial(tmp_path, "broken", 0) / "agent/fusor-run.json").write_text("{")
    (trial(tmp_path, "unfinished", 0) / "result.json").unlink()
    trial(tmp_path, "ungraded", None)
    trial(tmp_path, "partial", 1, configuration={})
    trial(tmp_path, "bad_time", 1, wall_clock_s=-1)
    trial(tmp_path, "bad_cost", 1, cost_usd="NaN")
    trial(tmp_path, "unknown", 0, cost_usd=None, delegation=None, delegation_counts=None)
    trial(tmp_path, "known", 1)
    summary, table = collect(tmp_path)
    assert summary["skipped"] == 7 and "Skipped 7" in table
    (row,) = summary["configurations"]
    assert row["attempted"] == 2
    assert row["unknown_cost_rows"] == 1
    assert row["mean_cost_usd"] is row["total_cost_usd"] is None
    assert row["delegation_runs"]["unknown"] == 1
    assert row["delegation_counts"]["child_sessions"] is None


def test_empty_job(tmp_path):
    summary, _ = collect(tmp_path)
    assert summary == {"configurations": [], "skipped": 0}


def test_build_identity_groups_repeats_and_separates_archives_and_commits(tmp_path):
    first = dict(PAIR, archive_sha256="a" * 64, fusor_version="fusor 0.1.0 (123456789abc)")
    # Even a shared short hash or identical --version output must not combine archives.
    second = dict(first, archive_sha256="a" * 63 + "b")
    different_commit = dict(first, fusor_version="fusor 0.1.0 (23456789abcd)")
    trial(tmp_path, "first", 1, configuration=first)
    trial(tmp_path, "repeat", 0, configuration=first)
    trial(tmp_path, "second", 0, configuration=second)
    trial(tmp_path, "other-commit", 1, configuration=different_commit)
    trial(tmp_path, "legacy", 0)
    summary, table = collect(tmp_path)
    rows = summary["configurations"]
    assert summary["skipped"] == 0 and len(rows) == 4
    assert "Archive" in table.splitlines()[0]
    for build in (first, second, different_commit):
        (row,) = (r for r in rows if r["configuration"] == build)
        assert row["attempted"] == (2 if build == first else 1)
        assert row["passed"] == int(build != second)
        assert build["archive_sha256"] in table
        assert build["fusor_version"] in table


def test_permissions_are_part_of_the_measurement(tmp_path):
    default = dict(
        PAIR,
        permission_mode="bypassPermissions",
        permission_profile="terminal-bench/deny-only.json",
    )
    strict = dict(
        PAIR, permission_mode="acceptEdits", permission_profile="profiles/permissions.json"
    )
    trial(tmp_path, "general", 1, configuration=default)
    trial(tmp_path, "restricted", 0, configuration=strict)
    trial(tmp_path, "legacy", 0)  # Older trials didn't record permissions.
    summary, table = collect(tmp_path)
    rows = summary["configurations"]
    assert len(rows) == 3
    for config in (default, strict):
        (row,) = (item for item in rows if item["configuration"] == config)
        assert row["attempted"] == 1
        assert row["passed"] == int(config == default)
        assert config["permission_mode"] in table and config["permission_profile"] in table


def test_delegation_counts_by_kind(tmp_path):
    trial(tmp_path, "one", 0, delegation_counts={"tasks": {"edit": 2, "review": 1}})
    trial(tmp_path, "two", 0, delegation_counts={"tasks": {"edit": 3}})
    summary, _ = collect(tmp_path)
    counts = summary["configurations"][0]["delegation_counts"]
    assert counts == {"tasks": {"edit": 5, "review": None}}

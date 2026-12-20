"""Exercise Harbor's raising exec helper with real Bash and a scripted Fusor."""

import asyncio
import hashlib
import json
import os
import subprocess
import sys
import tarfile
from contextlib import nullcontext
from dataclasses import dataclass
from pathlib import Path

import pytest

from fusor_agent import FusorAgent


CODE = Path(__file__).resolve().parents[3] / "crates/fusor-code"
FIXTURE = (CODE / "tests/fixtures/key-json.txt").read_text().splitlines()[1]
STATS = (CODE / "src/testdata/key_session_stats_json.txt").read_text()
SESSION = "019f1249-592a-7522-8f05-01ca8dd70bf6"
BUILD = "fusor 1.2.3 (0123456789ab)"
OPUS = "anthropic/claude-opus-5-5"
LUNA = "openai/gpt-6-luna"
ASTRA = "openai/gpt-6.3-astra"
TERRA = "openai/gpt-6.1-terra"
FABLE = "anthropic/claude-fable-5-2"
SONNET = "anthropic/claude-sonnet-5-5"
KEYS = {
    "ANTHROPIC_API_KEY": "sk-ant-test-key",
    "OPENAI_API_KEY": "sk-openai-test",
    "OPENROUTER_API_KEY": "sk-router-test",
}


@dataclass
class AgentContext:
    n_input_tokens: int | None = None
    n_cache_tokens: int | None = None
    n_output_tokens: int | None = None
    cost_usd: float | None = None
    model_usage: dict | None = None


class Environment:
    def __init__(self, directory):
        self.dir = directory
        self.commands = []
        self.build = BUILD
        self.exit_code = 0
        self.output = FIXTURE.replace("<<N>>", "12").replace("<<LEAD>>", SESSION)
        self.stats = STATS.replace("LEAD", SESSION)
        self.critic = False
        self.expected_keys = {"OPENAI_API_KEY": KEYS["OPENAI_API_KEY"]}
        self.echo_keys = False

    async def exec(self, command, env, cwd):
        assert cwd is None
        self.commands.append(command)
        keys = {k: v for k, v in env.items() if k.endswith("_API_KEY")}
        if keys:
            assert keys == self.expected_keys
        assert "UNRELATED" not in env
        command = command.replace("/installed-agent/", "./installed-agent/")
        command = command.replace("/tmp/", f"{self.dir}/")
        result = subprocess.run(
            ["bash", "-o", "pipefail", "-c", command],
            cwd=self.dir,
            env={
                "PATH": os.environ["PATH"],
                "TMPDIR": str(self.dir),
                "REPLY": self.output,
                "STATS": self.stats,
                "EXIT": str(self.exit_code),
                "HELP": "--critic-model <ID>" if self.critic else "--sidekick-model <ID>",
                "BUILD": self.build,
                "ECHO_KEYS": str(int(self.echo_keys)),
                **env,
            },
            text=True,
            capture_output=True,
        )
        if keys:
            assert all(v not in result.stdout + result.stderr for v in keys.values())
        return result

    @property
    def calls(self):
        calls = self.dir / "calls.jsonl"
        return (
            [json.loads(line) for line in calls.read_text().splitlines()] if calls.exists() else []
        )


@pytest.fixture
def env(tmp_path, monkeypatch):
    for name, value in KEYS.items():
        monkeypatch.setenv(name, value)
    installed = tmp_path / "installed-agent"
    installed.mkdir()
    (installed / "archive.sha256").write_text("a" * 64 + "\n")
    binary = installed / "fusor"
    binary.write_text(
        f"#!{sys.executable}\n"
        + r"""
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
if args == ["--version"]:
    assert not any(k.endswith("_API_KEY") for k in os.environ)
    print(os.environ["BUILD"])
    sys.exit()
if args == ["--help"]:
    print(os.environ["HELP"])
    sys.exit()
home = Path(os.environ["FUSOR_HOME"])
call = {"args": args, "home": str(home)}
if "-p" in args:
    call["instruction"] = sys.stdin.read()
    call["keys"] = sorted(k for k in os.environ if k.endswith("_API_KEY"))
    call["settings"] = json.loads((home / "settings.json").read_text())
    call["no_updates"] = os.environ["FUSOR_NO_UPDATE_CHECK"]
with open("calls.jsonl", "a") as f:
    print(json.dumps(call), file=f)
if args[0] == "stats":
    print(os.environ["STATS"])
    sys.exit(0 if os.environ["STATS"] else 1)
output = os.environ["REPLY"]
print("diagnostic", file=sys.stderr)
if os.environ["ECHO_KEYS"] == "1":
    for name in call["keys"]:
        value = os.environ[name]
        output = output.replace("hello", "hello " + value).replace("completed", value)
        print(value, file=sys.stderr)
print(output)
sys.exit(int(os.environ["EXIT"]))
"""
    )
    binary.chmod(0o755)
    return Environment(tmp_path)


def agent(env, **kwargs):
    return FusorAgent(
        logs_dir=env.dir / "logs",
        **{"model_name": LUNA, "version": "1.2.3", "max_budget_usd": 0.75, **kwargs},
    )


def run(env, instruction="fix it", **kwargs):
    context = AgentContext()
    asyncio.run(agent(env, **kwargs).run(instruction, env, context))
    return context


def record(env):
    return json.loads((env.dir / "logs/fusor-run.json").read_text())


@pytest.mark.parametrize("bad", [None, "", -1, True, "nan", float("inf"), "no"])
def test_requires_a_budget_before_setup(env, bad):
    with pytest.raises(ValueError, match="max_budget_usd"):
        agent(env, max_budget_usd=bad)
    assert not env.commands


def test_requires_both_explicit_arguments(env):
    with pytest.raises(ValueError, match="version"):
        FusorAgent(logs_dir=env.dir, model_name=LUNA, max_budget_usd=1)
    with pytest.raises(ValueError, match="max_budget_usd"):
        FusorAgent(logs_dir=env.dir, model_name=LUNA, version="1.2.3")


def test_installed_agent_setup(env):
    a = agent(env, extra_env=KEYS)
    assert a.name() == "fusor" and a.version() == "1.2.3"
    asyncio.run(a.setup(env))
    assert {"tar", "curl", "ca_certificates", "coreutils", "git"} <= set(env.dependencies)
    assert "version=1.2.3" in env.install and "SHA256SUMS" in env.install
    asyncio.run(agent(env, local_archive="/opt/local.tar.gz").setup(env))
    assert "/opt/local.tar.gz" in env.install and "curl" not in env.install


def test_local_builds_with_the_same_version_and_path_have_different_identities(env):
    binary = env.dir / "installed-agent/fusor"
    archive = env.dir / "build.tar.gz"
    configs = []
    for build in ("first", "second"):
        # The executable reports the same version and commit for both archives.
        with binary.open("a") as script:
            script.write(f"\n# {build}\n")
        with tarfile.open(archive, "w:gz") as bundle:
            bundle.add(binary, arcname="fusor")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        a = agent(env, local_archive=archive.name)
        asyncio.run(a.setup(env))
        # Run the root command captured by the stand-in in its scratch directory.
        installed = asyncio.run(env.exec(env.install, {}, None))
        assert installed.returncode == 0, installed.stderr
        archive.unlink()
        asyncio.run(a.run("fix it", env, AgentContext()))
        config = record(env)["configuration"]
        assert config["version"] == "1.2.3"
        assert config["fusor_version"] == BUILD
        assert config["archive_sha256"] == digest
        configs.append(config)
    assert configs[0] != configs[1]


def test_preinstalled_build_records_the_container_version_on_failure(env):
    env.build = "fusor 1.2.3"
    env.exit_code = 1
    a = agent(env, skip_install=True)
    asyncio.run(a.setup(env))
    with pytest.raises(RuntimeError, match="Fusor exited 1"):
        asyncio.run(a.run("fix it", env, AgentContext()))
    config = record(env)["configuration"]
    assert config["fusor_version"] == env.build
    assert config["archive_sha256"] == "a" * 64


@pytest.mark.parametrize("stamp", [None, "invalid", "f" * 63])
def test_missing_or_invalid_build_digest_stops_before_the_task(env, stamp):
    path = env.dir / "installed-agent/archive.sha256"
    if stamp is None:
        path.unlink()
    else:
        path.write_text(stamp)
    with pytest.raises(RuntimeError, match="archive"):
        run(env, skip_install=True)
    assert not env.calls


def test_empty_version_stops_before_the_task(env):
    env.build = ""
    with pytest.raises(RuntimeError, match="version"):
        run(env)
    assert not env.calls


@pytest.mark.parametrize(
    "lead,sidekick,critic",
    [
        (LUNA, None, None),
        (ASTRA, "none", None),
        (OPUS, None, None),
        (OPUS, LUNA, None),
        (ASTRA, TERRA, None),
        (FABLE, SONNET, None),
        (ASTRA, SONNET, None),
        (FABLE, SONNET, ASTRA),
        (ASTRA, SONNET, FABLE),
        ("openrouter/anthropic/claude-opus-5.5", LUNA, None),
    ],
)
def test_configurations(env, lead, sidekick, critic):
    env.critic = bool(critic)
    env.expected_keys = {}
    for role in (lead, sidekick, critic):
        if role and role != "none":
            name = role.split("/")[0].upper() + "_API_KEY"
            env.expected_keys[name] = KEYS[name]
    run(env, model_name=lead, sidekick=sidekick, critic=critic, effort="high")
    call, stats = env.calls
    assert call["keys"] == sorted(env.expected_keys)
    assert call["no_updates"] == "1"
    settings = call["settings"]
    assert settings["launchBanner"] == "off"
    assert set(settings["permissions"]) == {"deny"}
    assert set(settings["permissions"]["deny"]) == {
        "Bash(git push *)",
        "Bash(cargo publish *)",
        "Bash(npm publish *)",
        "Bash(pnpm publish *)",
        "Bash(yarn publish *)",
        "Bash(twine upload *)",
        "Bash(docker push *)",
    }
    args = call["args"]
    assert "-p" in args
    delegated = sidekick not in (None, "none")
    assert ("--approve-exec-config" in args) == delegated
    flags = {
        "--model": lead.replace("/", ":", 1),
        "--output-format": "json",
        "--trust": ".",
        "--permission-mode": "bypassPermissions",
        "--max-budget-usd": "0.75",
        "--effort": "high",
    }
    if sidekick in (None, "none"):
        assert "--no-delegate" in args and "--sidekick-model" not in args and "--land" not in args
    else:
        assert "--no-delegate" not in args
        flags.update({"--sidekick-model": sidekick.replace("/", ":", 1), "--land": "in-place"})
    if critic:
        flags["--critic-model"] = critic.replace("/", ":", 1)
    else:
        assert "--critic-model" not in args
    for name, expected in flags.items():
        assert args[args.index(name) + 1] == expected
    assert stats == {"args": ["stats", SESSION, "--json"], "home": call["home"]}
    config = record(env)["configuration"]
    assert config["lead"] == flags["--model"]
    assert config["permission_mode"] == "bypassPermissions"
    assert config["permission_profile"] == "terminal-bench/deny-only.json"
    assert config["approve_exec_config"] == delegated


@pytest.mark.parametrize("sidekick", [None, TERRA])
def test_accept_edits_uses_the_shared_eval_profile(env, sidekick):
    run(env, permission_mode="acceptEdits", sidekick=sidekick)
    call, _ = env.calls
    args = call["args"]
    assert args[args.index("--permission-mode") + 1] == "acceptEdits"
    assert "--approve-exec-config" not in args
    rules = call["settings"]["permissions"]
    assert rules["defaultMode"] == "acceptEdits"
    assert "Bash(pytest *)" in rules["allow"]
    assert "Bash(git push *)" in rules["deny"]
    assert "Bash(kubectl *)" in rules["deny"]
    config = record(env)["configuration"]
    assert config["permission_mode"] == "acceptEdits"
    assert config["permission_profile"] == "profiles/permissions.json"
    assert config["approve_exec_config"] is False


@pytest.mark.parametrize("mode", ["acceptEdit", "", None, True, []])
def test_invalid_permission_choice_cannot_fall_back_to_bypass(env, mode):
    with pytest.raises(ValueError, match="permission_mode"):
        agent(env, permission_mode=mode)
    assert not env.commands


def test_cannot_silently_drop_a_critic(env):
    with pytest.raises(RuntimeError, match="this Fusor version has no critic"):
        run(env, model_name=FABLE, sidekick=SONNET, critic=ASTRA)
    assert not env.calls


@pytest.mark.parametrize("model", [None, "astra", "madeup/model", "openai/"])
def test_invalid_provider_or_missing_model(env, model):
    with pytest.raises(ValueError, match="provider/model"):
        run(env, model_name=model)
    assert not env.commands


def test_prompt_bytes_and_fresh_home(env):
    prompt = """-p "don't expand" ' here
$(touch SUBSTITUTION) `touch BACKTICKS` $HOME; %s \\ π
"""
    run(env, prompt)
    run(env, "next")
    first, _, second, _ = env.calls
    assert first["instruction"] == prompt and "--effort" not in first["args"]
    assert first["home"] != second["home"]
    assert not (env.dir / "SUBSTITUTION").exists()
    assert not (env.dir / "BACKTICKS").exists()


def test_result_uses_metered_fusor_fields_and_cache_reads(env):
    env.expected_keys["ANTHROPIC_API_KEY"] = KEYS["ANTHROPIC_API_KEY"]
    context = run(env, model_name=OPUS, sidekick=LUNA)
    assert (context.n_input_tokens, context.n_cache_tokens, context.n_output_tokens) == (
        130,
        10,
        25,
    )
    assert context.cost_usd == 0.0005716
    luna = context.model_usage["openai:gpt-6-luna"]
    assert (luna.n_input_tokens, luna.n_cache_tokens, luna.n_output_tokens) == (90, 10, 5)
    assert luna.cost_usd == 0.0000116
    result = json.loads((env.dir / "logs/fusor-result.json").read_text())
    assert result == json.loads(env.output)
    assert (env.dir / "logs/fusor-stderr.txt").read_text() == "diagnostic\n"
    row = record(env)
    assert row["cost_usd"] == context.cost_usd and row["wall_clock_s"] >= 0
    for field in ("outcome", "sidekick_usd", "delegation", "cost_by_model"):
        assert row[field] == result["fusor"][field]
    assert row["delegation_counts"] == {
        "child_sessions": 1,
        "router_overrides": None,
        "held": 0,
        "landed": 0,
    }


def test_stats_counts_and_fallback_to_solo_are_visible(env):
    obj = json.loads(env.output)
    obj["fusor"]["delegation"] = "off: not a git repository"
    obj["usage"] = obj["total_cost_usd"] = obj["fusor"]["total_cost_usd"] = None
    env.output = json.dumps(obj)
    env.stats = json.dumps({"child_sessions": 0, "delegation": {"tasks": {"edit": 0}}})
    context = run(env)
    assert context.cost_usd is context.n_input_tokens is None
    row = record(env)
    assert row["delegation"].startswith("off:")
    assert row["delegation_counts"]["tasks"]["edit"] == 0
    assert row["cost_usd"] is None


@pytest.mark.parametrize("exit_code", [0, 1, 2, 3, 4, 5, 6, 7, 130, 127])
def test_records_the_real_exit_even_when_subtype_says_success(env, exit_code):
    env.exit_code = exit_code
    env.stats = ""
    context = AgentContext()
    expected = nullcontext() if exit_code in {0, 4, 5, 7} else pytest.raises(RuntimeError)
    with expected:
        asyncio.run(agent(env).run("fix it", env, context))
    assert context.cost_usd == 0.0005716
    assert record(env)["exit_code"] == exit_code
    assert record(env)["delegation_counts"]["child_sessions"] is None
    assert len(env.calls) == 2


def test_missing_json_does_not_hide_a_limit(env):
    env.output = ""
    env.exit_code = 5
    env.stats = ""
    run(env)
    assert record(env)["cost_usd"] is None
    assert record(env)["exit_code"] == 5
    assert env.calls[-1]["args"] == ["stats", "last", "--json"]


def test_keys_are_selected_and_redacted_before_recording_even_on_error(env, caplog):
    extra = {
        "ANTHROPIC_API_KEY": "sk-ant-override",
        "OPENROUTER_API_KEY": "sk-unneeded",
        "UNRELATED": "private-setting",
    }
    env.expected_keys["ANTHROPIC_API_KEY"] = extra["ANTHROPIC_API_KEY"]
    env.echo_keys = True
    env.exit_code = 1
    with pytest.raises(RuntimeError) as error:
        run(env, model_name=OPUS, sidekick=LUNA, extra_env=extra)
    assert env.calls[0]["keys"] == sorted(env.expected_keys)
    recorded = "".join(path.read_text() for path in (env.dir / "logs").iterdir())
    assert "[REDACTED]" in recorded
    for secret in (*KEYS.values(), *extra.values()):
        assert secret not in recorded + str(error.value) + caplog.text + "".join(env.commands)


def test_missing_provider_key_fails_before_the_run(env, monkeypatch):
    monkeypatch.delenv("OPENAI_API_KEY")
    with pytest.raises(ValueError, match="OPENAI_API_KEY"):
        run(env)
    assert not env.calls


def test_transport_errors_cannot_echo_the_environment(env, monkeypatch):
    execute = env.exec

    async def fail_on_run(command, variables, cwd):
        if "OPENAI_API_KEY" in variables:
            raise OSError(f"could not execute with {variables}")
        return await execute(command, variables, cwd)

    monkeypatch.setattr(env, "exec", fail_on_run)
    with pytest.raises(RuntimeError, match="execute Fusor") as error:
        run(env)
    assert KEYS["OPENAI_API_KEY"] not in str(error.value)


def test_override_does_not_disable_redaction_of_the_host_key(env):
    with pytest.raises(ValueError, match="provider key"):
        run(
            env,
            instruction=KEYS["ANTHROPIC_API_KEY"],
            extra_env={"ANTHROPIC_API_KEY": "sk-ant-override"},
        )
    assert not env.commands


def test_local_archive_must_not_put_credentials_in_the_command(env):
    with pytest.raises(ValueError, match="provider key"):
        asyncio.run(agent(env, local_archive="/opt/" + KEYS["OPENAI_API_KEY"]).setup(env))
    assert not hasattr(env, "install")


def test_stats_transport_failure_keeps_delegation_outcome_and_cost(env, monkeypatch):
    execute = env.exec

    async def fail_on_stats(command, variables, cwd):
        if " stats " in command:
            raise TimeoutError("stats unavailable")
        return await execute(command, variables, cwd)

    monkeypatch.setattr(env, "exec", fail_on_stats)
    data = json.loads(env.output)
    data["fusor"]["held"] = [{"landing": "L1"}]
    data["fusor"]["outcome"].update(exit_code=7, needs_you=True)
    env.output = json.dumps(data)
    env.exit_code = 7
    assert run(env).cost_usd == data["total_cost_usd"]
    row = record(env)
    assert row["exit_code"] == 7 and row["outcome"]["needs_you"]
    assert row["delegation_counts"]["held"] == 1
    assert row["delegation_counts"]["child_sessions"] is None


def test_bad_stats_cannot_hide_a_pause(env):
    env.stats = '{"delegation": "on"}'
    env.exit_code = 4
    run(env)
    assert record(env)["exit_code"] == 4


def test_invalid_stdout_is_saved_without_secrets(env):
    env.output = "hello broken"
    env.echo_keys = True
    with pytest.raises(RuntimeError, match="JSON result"):
        run(env)
    assert record(env)["cost_usd"] is None
    assert "[REDACTED]" in (env.dir / "logs/fusor-stdout.txt").read_text()
    assert json.loads((env.dir / "logs/fusor-result.json").read_text()) is None


def test_per_model_usage_can_be_validated_by_the_runner(env):
    from types import SimpleNamespace

    class TypedContext(AgentContext):
        def __init__(self, model_usage=None):
            super().__init__(
                model_usage={
                    name: SimpleNamespace(**row) for name, row in (model_usage or {}).items()
                }
            )

        @classmethod
        def model_validate(cls, data):
            return cls(**data)

    env.output = (CODE / "src/testdata/key_session_result.txt").read_text().replace("LEAD", SESSION)
    context = TypedContext()
    asyncio.run(agent(env).run("read it", env, context))
    luna = context.model_usage["openai:gpt-6-luna"]
    assert isinstance(luna, SimpleNamespace)
    assert context.n_cache_tokens == luna.n_cache_tokens == 20  # Exclude 30 cache writes.
    assert context.cost_usd == luna.cost_usd == 0.36

"""Run one pinned Fusor build inside a disposable Harbor task environment."""

import json
import math
import os
import re
import shlex
import time
from dataclasses import dataclass
from pathlib import Path

from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template

from install_fusor import ARCHIVE_SHA256, install_command, pinned_version

BINARY = "/installed-agent/fusor"
EVALS = Path(__file__).resolve().parents[1]
PERMISSION_PROFILES = {
    "bypassPermissions": "terminal-bench/deny-only.json",
    "acceptEdits": "profiles/permissions.json",
}
KEYS = {
    "anthropic": "ANTHROPIC_API_KEY",
    "openai": "OPENAI_API_KEY",
    "openrouter": "OPENROUTER_API_KEY",
}


def model_id(name):
    provider, _, model = name.partition("/") if isinstance(name, str) else ("", "", "")
    if provider not in KEYS or not model or any(c.isspace() for c in model):
        raise ValueError("Use provider/model with anthropic, openai or openrouter")
    return f"{provider}:{model}"


def budget(value):
    try:
        cap = float(value)
    except (TypeError, ValueError, OverflowError):
        cap = math.nan
    if isinstance(value, bool) or not math.isfinite(cap) or cap < 0:
        raise ValueError("A finite, nonnegative --ak max_budget_usd=AMOUNT is required")
    return cap


# Filter both streams before Harbor sees them. Bash builtins keep key values
# out of subprocess arguments and no unfiltered output goes to the log mount.
_REDACT = r"""
redact() {
    local data key
    IFS= read -r -d '' data || :
    for key in "${ANTHROPIC_API_KEY:-}" "${OPENAI_API_KEY:-}" "${OPENROUTER_API_KEY:-}"; do
        if [[ -n "$key" ]]; then data=${data//"$key"/[REDACTED]}; fi
    done
    printf '%s' "$data"
}
"""


def run_command(args, instruction):
    # The helper raises on nonzero status. Return the real status on a separate
    # line, even if Fusor was unable to emit JSON or ended with subtype=success.
    # Descriptor 3 carries stdout to the outer filter. The inner one sees stderr.
    script = (
        _REDACT
        + f"""
status=0
{{
    printf '%s' {shlex.quote(instruction)} | {shlex.join(args)} 2>&1 >&3 | redact >&2
}} 3>&1 | redact || status=$?
printf '\\nFUSOR_EXIT=%d\\n' "$status"
"""
    )
    return shlex.join(["bash", "-o", "pipefail", "-c", script])


def parse_object(text):
    try:
        data = json.loads(text)
    except ValueError:
        return {}
    return data if isinstance(data, dict) else {}


@dataclass
class ModelUsage:
    n_input_tokens: int
    n_cache_tokens: int
    n_output_tokens: int
    cost_usd: float | None


def populate(context, result):
    usage = result.get("usage") or {}
    context.n_input_tokens = usage.get("input_tokens")
    context.n_cache_tokens = usage.get("cache_read_input_tokens")
    context.n_output_tokens = usage.get("output_tokens")
    context.cost_usd = result.get("total_cost_usd")

    models = result.get("fusor", {}).get("model_usage")
    if models is not None:
        rows = {}
        for name, tally in models.items():
            cost = tally.get("cost_usd")
            rows[name] = dict(
                n_input_tokens=tally["input"],
                n_cache_tokens=tally["cache_read"],
                n_output_tokens=tally["output"],
                cost_usd=float(cost) if cost is not None else None,
            )
        # Let typed Harbor contexts construct their own per-model objects.
        if hasattr(context, "model_validate"):
            context.model_usage = type(context)(model_usage=rows).model_usage
        else:
            context.model_usage = {k: ModelUsage(**v) for k, v in rows.items()}


class FusorAgent(BaseInstalledAgent):
    def __init__(
        self,
        logs_dir,
        prompt_template_path=None,
        version=None,
        extra_env=None,
        *,
        max_budget_usd=None,
        effort=None,
        sidekick=None,
        critic=None,
        local_archive=None,
        permission_mode="bypassPermissions",
        **kwargs,
    ):
        version = pinned_version(version)
        cap = budget(max_budget_usd)
        if not isinstance(permission_mode, str) or permission_mode not in PERMISSION_PROFILES:
            raise ValueError("permission_mode must be bypassPermissions or acceptEdits")
        # Do not let the base merge unselected credentials into every exec.
        super().__init__(
            logs_dir,
            prompt_template_path=prompt_template_path,
            version=version,
            extra_env={},
            **kwargs,
        )
        self.local_archive = local_archive
        sidekick = None if sidekick in (None, "none") else model_id(sidekick)
        self.configuration = {
            "version": version,
            "max_budget_usd": cap,
            "effort": effort,
            "lead": model_id(self.model_name),
            "sidekick": sidekick,
            "critic": None if critic in (None, "none") else model_id(critic),
            "permission_mode": permission_mode,
            "permission_profile": PERMISSION_PROFILES[permission_mode],
            # Merging a delegated build script needs a separate unattended approval.
            "approve_exec_config": sidekick is not None and permission_mode == "bypassPermissions",
        }
        host = {name: os.getenv(name) for name in KEYS.values()}
        extra = {name: (extra_env or {}).get(name) for name in KEYS.values()}
        self._keys = {name: extra[name] or host[name] for name in KEYS.values()}
        self._secrets = sorted(
            filter(None, {*extra.values(), *host.values()}), key=len, reverse=True
        )

    @staticmethod
    def name():
        return "fusor"

    def version(self):
        return self._version

    async def install(self, environment):
        command = install_command(self.version(), self.local_archive)
        self._check_command(command)
        await self.ensure_system_dependencies(
            environment, ("curl", "tar", "ca_certificates", "coreutils", "git", "bash")
        )
        await self.exec_as_root(environment, command=command)

    def _credentials(self):
        selected = {}
        for role in ("lead", "sidekick", "critic"):
            model = self.configuration[role]
            if model:
                name = KEYS[model.partition(":")[0]]
                if not self._keys[name]:
                    raise ValueError(f"Missing {name} for the {role}")
                selected[name] = self._keys[name]
        return selected

    def _redact(self, text):
        for key in self._secrets:
            text = text.replace(key, "[REDACTED]")
            text = text.replace(json.dumps(key)[1:-1], "[REDACTED]")
        return text

    def _check_command(self, text):
        if any(key in text for key in self._secrets):
            raise ValueError("Refusing to put a provider key on the command line")

    async def _prepare(self, environment):
        profile = EVALS / self.configuration["permission_profile"]
        settings = json.loads(profile.read_text())
        settings.update(launchBanner="off", updateCheck=False)
        # Leave the task's working directory and Git state alone. Fusor checks
        # repository support and records any fallback in fusor.delegation.
        setup = await self.exec_as_agent(
            environment,
            command=f"""set -eu
root=$(mktemp -d /tmp/fusor.XXXXXXXXXX)
mkdir "$root/home" "$root/claude" "$root/tasks"
printf '%s' {shlex.quote(json.dumps(settings))} > "$root/home/settings.json"
echo "$root"
git rev-parse --verify -q 'HEAD^{{commit}}' 2>/dev/null || :
""",
        )
        root, _, commit = setup.stdout.strip().partition("\n")
        return {
            "FUSOR_HOME": f"{root}/home",
            "CLAUDE_CONFIG_DIR": f"{root}/claude",
            "FUSOR_TASKS_DIR": f"{root}/tasks",
            "FUSOR_NO_UPDATE_CHECK": "1",
        }, commit or None

    async def _build(self, environment, env):
        # Read the installed image even when Harbor skipped installation.
        # Run the binary as the agent, before providing any credentials.
        reply = await self.exec_as_agent(
            environment, command=f"cat {ARCHIVE_SHA256} && {BINARY} --version", env=env
        )
        digest, _, version = self._redact(reply.stdout or "").strip().partition("\n")
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise RuntimeError("Missing or invalid Fusor archive SHA-256. Reinstall the agent.")
        if not version.startswith("fusor ") or "\n" in version:
            raise RuntimeError("Invalid output from fusor --version")
        return {"archive_sha256": digest, "fusor_version": version}

    async def _stats(self, environment, env, session):
        # This home contains only this attempt. "last" selects the latest lead
        # when a failed run didn't give us a session id.
        command = shlex.join([BINARY, "stats", session or "last", "--json"])
        try:
            reply = await self.exec_as_agent(environment, command=command, env=env)
        except Exception:
            # A failed stats lookup must not discard a gradable trial.
            return {}
        return parse_object(self._redact(reply.stdout or ""))

    @with_prompt_template
    async def run(self, instruction, environment, context):
        config = self.configuration
        args = [
            BINARY,
            "-p",
            "--output-format",
            "json",
            "--trust",
            ".",
            "--permission-mode",
            config["permission_mode"],
            "--model",
            config["lead"],
            "--max-budget-usd",
            str(config["max_budget_usd"]),
        ]
        if config["effort"] is not None:
            args.extend(["--effort", config["effort"]])
        if config["sidekick"]:
            args.extend(["--sidekick-model", config["sidekick"], "--land", "in-place"])
            if config["approve_exec_config"]:
                args.append("--approve-exec-config")
        else:
            args.append("--no-delegate")
        if config["critic"]:
            help_text = await self.exec_as_agent(environment, command=f"{BINARY} --help")
            if "--critic-model" not in help_text.stdout.split():
                raise RuntimeError("this Fusor version has no critic")
            args.extend(["--critic-model", config["critic"]])

        keys = self._credentials()
        self._check_command(instruction)
        command = run_command(args, instruction)
        self._check_command(command)
        env, commit = await self._prepare(environment)
        build = await self._build(environment, env)
        start = time.monotonic()
        try:
            reply = await self.exec_as_agent(environment, command=command, env={**env, **keys})
        except Exception:
            # A transport error may include the exec environment.
            raise RuntimeError("Harbor could not execute Fusor") from None
        elapsed = time.monotonic() - start
        stdout, marker, status = self._redact(reply.stdout or "").rpartition("FUSOR_EXIT=")
        if not marker or not status.strip().isdigit():
            raise RuntimeError("Harbor returned no Fusor exit status")
        code = int(status)
        result = parse_object(stdout)
        info = result.get("fusor", {})
        self.logs_dir.mkdir(parents=True, exist_ok=True)
        (self.logs_dir / "fusor-stderr.txt").write_text(self._redact(reply.stderr or ""))
        (self.logs_dir / "fusor-result.json").write_text(json.dumps(result or None) + "\n")
        if not result and stdout.strip():
            (self.logs_dir / "fusor-stdout.txt").write_text(stdout)

        stats = await self._stats(environment, env, result.get("session_id"))
        counts = {name: stats.get(name) for name in ("child_sessions", "router_overrides")}
        for name in ("landed", "held"):
            if isinstance(info.get(name), list):
                counts[name] = len(info[name])
        if isinstance(stats.get("delegation"), dict):
            counts.update(stats["delegation"])
        row = {
            "configuration": {**config, **build},
            "git_commit": commit,
            "exit_code": code,
            "subtype": result.get("subtype"),
            "outcome": info.get("outcome"),
            "cost_usd": result.get("total_cost_usd"),
            "cost_by_model": info.get("cost_by_model"),
            "sidekick_usd": info.get("sidekick_usd"),
            "delegation": info.get("delegation"),
            "delegation_counts": counts,
            "wall_clock_s": elapsed,
        }
        (self.logs_dir / "fusor-run.json").write_text(
            self._redact(json.dumps(row, indent=2)) + "\n"
        )
        populate(context, result)
        if code not in (0, 4, 5, 7):
            raise RuntimeError(f"Fusor exited {code}. See fusor-stderr.txt")
        if code == 0 and result.get("type") != "result":
            raise RuntimeError("Fusor returned no JSON result")

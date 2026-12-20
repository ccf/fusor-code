"""Make the same modules importable as in the Harbor launch directory."""

import sys
from pathlib import Path
from types import ModuleType

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

# Only the installed-agent interface in the reference is available offline.


class BaseInstalledAgent:
    def __init__(
        self,
        logs_dir,
        prompt_template_path=None,
        version=None,
        extra_env=None,
        *,
        config=None,
        skip_install=False,
        model_name=None,
        **kwargs,
    ):
        self.logs_dir = logs_dir
        self._version = version
        self.model_name = model_name
        self.extra_env = extra_env or {}
        self.skip_install = skip_install

    async def setup(self, environment):
        if not self.skip_install:
            await self.install(environment)
        await self.configure(environment)

    async def configure(self, environment):
        pass

    async def ensure_system_dependencies(self, environment, dependencies):
        environment.dependencies = dependencies

    async def exec_as_agent(self, environment, command, env=None, cwd=None, timeout_sec=None):
        result = await environment.exec(command, {**self.extra_env, **(env or {})}, cwd)
        if result.returncode:
            raise RuntimeError(result.stderr)
        return result

    async def exec_as_root(self, environment, command, env=None, cwd=None, timeout_sec=None):
        assert not self.extra_env and not env
        environment.install = command


base = ModuleType("harbor.agents.installed.base")
base.BaseInstalledAgent = BaseInstalledAgent
base.with_prompt_template = lambda fn: fn
sys.modules[base.__name__] = base

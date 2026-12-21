"""Build a scripted Fusor, then record its first launch in an isolated tmux."""

import fcntl
import json
import os
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path

from render import BANNER, COLS, PANE_ROWS, layout, plain, render

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]


def build():
    # Ask Cargo which binary it just built, including with a custom target directory.
    output = subprocess.check_output(
        [
            "cargo",
            "build",
            "--locked",
            "-p",
            "fusor-code",
            "--bin",
            "fusor",
            "--features",
            "test-rig,fusor-tui/test-rig",
            "--message-format=json-render-diagnostics",
        ],
        cwd=ROOT,
    )
    for message in map(json.loads, output.splitlines()):
        if message.get("executable") and message["target"]["name"] == "fusor":
            if not message["profile"]["debug_assertions"] or "test-rig" not in message["features"]:
                raise RuntimeError("The scripted provider requires a debug test-rig build")
            return Path(message["executable"]).resolve()
    raise RuntimeError("Cargo did not report a fusor binary")


def prepare(root, binary, port):
    home = root / "home"
    fusor = home / ".fusor"
    claude = home / ".claude"
    project = home / "src" / "app"
    for directory in (home, fusor, claude, project, root / "bin"):
        directory.mkdir(mode=0o700, parents=True)
    shutil.copy(binary, root / "bin" / "fusor")

    provider = root / "script.json"
    provider.write_text("[false, []]")
    settings = {
        "updateCheck": False,
        "providers": {
            name: {"baseUrl": f"http://127.0.0.1:{port}"}
            for name in ("anthropic", "openai", "openrouter")
        },
        "lead": {"model": "anthropic:claude-opus-5-5"},
        "sidekick": {"model": "anthropic:claude-haiku-5-5"},
    }
    (fusor / "settings.json").write_text(json.dumps(settings))
    env = {
        "HOME": str(home),
        "FUSOR_HOME": str(fusor),
        "CLAUDE_CONFIG_DIR": str(claude),
        "PATH": f"{root}/bin:/usr/bin:/bin",
        "SHELL": "/bin/sh",
        "PS1": "$ ",
        "LC_ALL": "en_US.UTF-8",
        "COLORTERM": "truecolor",
        "TERM": "xterm-256color",
        "FUSOR_FAKE_PROVIDER": str(provider),
        "ANTHROPIC_API_KEY": "fake-" + secrets.token_hex(16),
    }
    # Delegation needs a repository with history. Import an anonymous empty
    # tree into the disposable project, independent of the caller's repository.
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=project, env=env, check=True)
    subprocess.run(
        ["git", "fast-import", "--quiet"],
        cwd=project,
        env=env,
        check=True,
        input=b"commit refs/heads/main\ncommitter  <> 1 +0000\ndata 4\nseed\ndone\n",
    )
    return project, env


def record(tmux, fusor):
    def wait_for(needle, absent=None):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            pane = tmux("capture-pane", "-e", "-p")
            if needle in pane and (not absent or absent not in pane):
                return pane
            time.sleep(0.01)
        raise RuntimeError(f"Timed out waiting for {needle!r}: {pane!r}")

    prompt = [wait_for("$")]
    for i, ch in enumerate("fusor", 1):
        tmux("send-keys", "-l", ch)
        prompt.append(wait_for("$ " + "fusor"[:i]))
    tmux("send-keys", "Enter")
    prompt.append(wait_for("keys active in a moment"))
    prompt.append(wait_for("Enter chooses", absent="keys active"))
    # As in the trust terminal test, hold the lock long enough to see Saving….
    with (fusor / "trust.lock").open("a") as lock:
        os.fchmod(lock.fileno(), 0o600)
        fcntl.flock(lock, fcntl.LOCK_EX)
        tmux("send-keys", "Enter")
        prompt.append(wait_for("Saving…"))
    prompt.append(wait_for("Trusted "))

    banner = []
    previous = None
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        pane = tmux("capture-pane", "-e", "-p")
        # tmux can catch Ratatui halfway through a repaint. Keep a frame
        # only after two consecutive samples agree.
        if pane != previous:
            previous = pane
            continue
        if "█" in pane and "Ready" in pane and (not banner or pane != banner[-1]):
            banner.append(pane)
            if "✦" in pane and "Trusted " in pane and "Fusor Code" in pane:
                return prompt, banner
    raise RuntimeError(f"Timed out waiting for the chat: {pane!r}")


def capture(binary):
    # Keep the copied executable and socket outside the workspace and Cargo's
    # build tree. A bound, non-listening port refuses connections throughout.
    with (
        tempfile.TemporaryDirectory(prefix="fusor-picture-", dir="/tmp") as tmp,
        socket.socket() as sock,
    ):
        root = Path(tmp).resolve()
        if ROOT in root.parents or binary.parent.parent in root.parents:
            raise RuntimeError("Choose a temporary directory outside the build tree")
        sock.bind(("127.0.0.1", 0))
        project, env = prepare(root, binary, sock.getsockname()[1])
        executable = shutil.which("tmux")
        if not executable:
            raise RuntimeError("Install tmux to record the startup picture")
        command = [executable, "-u", "-f", "/dev/null", "-S", str(root / "socket")]

        def tmux(*args):
            return subprocess.check_output(
                command + list(args), cwd=project, env=env, encoding="utf-8", timeout=10
            )

        tmux("new-session", "-d", "-x", str(COLS), "-y", str(PANE_ROWS), "/bin/sh", "-i")
        try:
            prompt, banner = record(tmux, Path(env["FUSOR_HOME"]))
            return prompt, banner, str(project)
        finally:
            tmux("kill-server")


def main():
    binary = build()
    # A busy terminal can miss a 30 ms frame. Start over in a new home
    # rather than stretching or inventing a missing frame.
    for _ in range(3):
        prompt, banner, project = capture(binary)
        if len(banner) == len(BANNER):
            break
        print(f"Captured {len(banner)} of {len(BANNER)} banner frames")
    else:
        raise RuntimeError("Incomplete animation, leaving the picture unchanged")

    svg = render(prompt, banner, project)
    picture = HERE.parent / "fusor-startup.svg"
    picture.write_text(svg, encoding="utf-8")
    print(f"{picture.name} ({picture.stat().st_size} bytes)")
    for row in layout(banner[-1], project, True):
        print(plain(row).rstrip())


if __name__ == "__main__":
    main()

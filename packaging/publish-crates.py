"""Publish in dependency order. Run test_publish_crates.py for an offline rehearsal."""

import argparse
import json
import re
import subprocess
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen


CRATES = (
    "fusor-protocol", "fusor-config", "fusor-secrets", "fusor-git",
    "fusor-policy", "fusor-provider", "fusor-store", "fusor-tools",
    "fusor-agent", "fusor-supervisor", "fusor-tui", "fusor-code",
)
RATE_LIMIT = re.compile(
    r"\b(?:HTTP(?:/[\d.]+)?|status(?: code)?|got)[: ]+429\b|\b429 Too Many Requests\b",
    re.IGNORECASE,
)


def published(name, version, local_index):
    # All our names share the same crates.io sparse index prefix.
    path = f"fu/so/{name}"
    if local_index:
        entry = local_index / path
        data = entry.read_bytes() if entry.exists() else b""
    else:
        try:
            with urlopen(f"https://index.crates.io/{path}", timeout=30) as response:
                data = response.read()
        except HTTPError as error:
            if error.code == 404:
                return False
            raise
    return any(json.loads(line)["vers"] == version for line in data.splitlines())


def publish(name, version, local_index):
    command = ["cargo", "publish", "--locked", "--no-verify", "-p", name]
    if local_index:
        command.extend(["--dry-run", "--offline"])

    # One initial attempt and up to 11 one-minute waits per crate.
    deadline = time.monotonic() + 11 * 60
    for attempt in range(12):
        try:
            if published(name, version, local_index):
                print(f"Skipping {name}@{version} (already published)", flush=True)
                return
        except HTTPError as error:
            if error.code != 429:
                raise
        else:
            result = subprocess.run(
                command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
            )
            print(result.stdout, end="", flush=True)
            if result.returncode == 0:
                return
            if not RATE_LIMIT.search(result.stdout):
                raise SystemExit(result.returncode)
        remaining = deadline - time.monotonic()
        if attempt == 11 or remaining <= 0:
            raise SystemExit(f"{name}@{version} still rate limited after {attempt} retries")
        print(f"HTTP 429 for {name}@{version}, retrying ({attempt + 1}/11)", flush=True)
        if not local_index:
            time.sleep(min(60, remaining))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument(
        "--dry-run", type=Path, nargs="?", const=Path.cwd(), metavar="DIR",
        help="use a local sparse index (default cwd), offline cargo dry runs and no sleeps",
    )
    args = parser.parse_args()
    for crate in CRATES:
        publish(crate, args.version, args.dry_run)

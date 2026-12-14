"""Exercise the release loop with a local sparse index and a fake cargo on PATH."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().with_name("publish-crates.py")


class PublishTests(unittest.TestCase):
    def setUp(self):
        target = SCRIPT.parents[1] / "target"
        target.mkdir(exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=target)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.index = self.root / "fu/so"
        self.index.mkdir(parents=True)

    def publish(self, behavior="", expected_status=0):
        cargo = self.root / "cargo"
        cargo.write_text('#!/bin/sh\nset -eu\necho "$*" >> calls\n' + behavior)
        cargo.chmod(0o755)
        result = subprocess.run(
            [sys.executable, SCRIPT, "1.2.3", "--dry-run"],
            cwd=self.root, env={"PATH": str(self.root)}, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, expected_status, result.stdout + result.stderr)
        names = []
        for call in (self.root / "calls").read_text().splitlines():
            name = call.split()[4]
            self.assertEqual(call, f"publish --locked --no-verify -p {name} --dry-run --offline")
            names.append(name)
        return names

    def test_skip_only_exact_version_and_publish_in_order(self):
        (self.index / "fusor-protocol").write_text('{"vers":"1.2.2"}\n{"vers":"1.2.3"}\n')
        (self.index / "fusor-config").write_text('{"vers":"1.2.30"}\n')
        self.assertEqual(self.publish(), [
            "fusor-config", "fusor-secrets", "fusor-git", "fusor-policy",
            "fusor-provider", "fusor-store", "fusor-tools", "fusor-agent",
            "fusor-supervisor", "fusor-tui", "fusor-code",
        ])

    def test_rate_limit_then_success(self):
        names = self.publish("""
            if [ ! -f retried ]; then
                : > retried
                echo 'the remote server responded with an error (status 429 Too Many Requests)' >&2
                exit 101
            fi
        """)
        self.assertEqual(names[:3], ["fusor-protocol", "fusor-protocol", "fusor-config"])
        self.assertEqual(len(names), 13)

    def test_rate_limit_expires(self):
        names = self.publish("echo 'HTTP 429' >&2\nexit 101", expected_status=1)
        self.assertEqual(names, ["fusor-protocol"] * 12)

    def test_hard_error_stops_immediately(self):
        names = self.publish("echo 'HTTP 403' >&2\nexit 101", expected_status=101)
        self.assertEqual(names, ["fusor-protocol"])


if __name__ == "__main__":
    unittest.main()

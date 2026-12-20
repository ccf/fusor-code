"""Run the installer in a scratch directory with offline curl and uname."""

import hashlib
import os
import subprocess
import tarfile

import pytest

from install_fusor import install_command, pinned_version


@pytest.mark.parametrize("version", [None, "", "latest", "1.0", 1, "1.0.0; echo no"])
def test_requires_an_explicit_version(version):
    with pytest.raises(ValueError, match="version"):
        pinned_version(version)


def test_version_with_prerelease():
    assert pinned_version("v1.2.3-rc.1") == "1.2.3-rc.1"


@pytest.fixture
def install(tmp_path, monkeypatch):
    (tmp_path / "installed-agent").mkdir()
    monkeypatch.setenv("PATH", f"{tmp_path}:{os.environ['PATH']}")
    monkeypatch.setenv("RELEASE", str(tmp_path))
    for tool, body in {
        "uname": 'echo "$ARCH"',
        "curl": """
            test "$2" = -o
            test "${4%/*}" = https://github.com/ccf/fusor-code/releases/download/v1.2.3
            cp "$RELEASE/${4##*/}" "$3"
        """,
    }.items():
        path = tmp_path / tool
        path.write_text(f"#!/bin/sh\nset -eu\n{body}\n")
        path.chmod(0o755)

    def run(arch, local_archive=None):
        monkeypatch.setenv("ARCH", arch)
        command = install_command("1.2.3", local_archive).replace(
            "/installed-agent", "./installed-agent"
        )
        return subprocess.run(
            ["bash", "-o", "pipefail", "-c", command],
            cwd=tmp_path,
            capture_output=True,
            text=True,
        )

    return run


def make_archive(path):
    payload = path.parent / "payload"
    payload.write_text("test binary")
    with tarfile.open(path, "w:gz") as archive:
        archive.add(payload, arcname="fusor")
    return hashlib.sha256(path.read_bytes()).hexdigest()


@pytest.mark.parametrize("arch", ["x86_64", "aarch64"])
def test_install_release_for_container_architecture(tmp_path, install, arch):
    name = f"fusor-1.2.3-{arch}-unknown-linux-gnu.tar.gz"
    digest = make_archive(tmp_path / name)
    sums = tmp_path / "SHA256SUMS"
    sums.write_text(f"{digest}  another.tar.gz\n{'0' * 64}  {name}\n")
    result = install(arch)
    binary = tmp_path / "installed-agent/fusor"
    stamp = tmp_path / "installed-agent/archive.sha256"
    assert result.returncode != 0 and "checksum" in result.stderr
    assert not binary.exists() and not stamp.exists()

    sums.write_text(f"{'0' * 64}  another.tar.gz\n{digest}  {name}\n")
    result = install(arch)
    assert result.returncode == 0, result.stderr
    assert binary.read_text() == "test binary"
    assert os.access(binary, os.X_OK)
    assert stamp.read_text().strip() == digest


def test_unsupported_architecture(install):
    result = install("other")
    assert result.returncode != 0 and "architecture" in result.stderr


def test_local_archive_needs_no_release(tmp_path, install):
    archive = tmp_path / "unreleased '$(false)' build.tar.gz"
    digest = make_archive(archive)
    result = install("x86_64", str(archive))
    assert result.returncode == 0, result.stderr
    assert (tmp_path / "installed-agent/fusor").read_text() == "test binary"
    assert (tmp_path / "installed-agent/archive.sha256").read_text().strip() == digest

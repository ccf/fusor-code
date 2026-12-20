"""Build the install command for Harbor's Linux task container."""

import re
import shlex

ARCHIVE_SHA256 = "/installed-agent/archive.sha256"


def pinned_version(version: str | None) -> str:
    if not isinstance(version, str) or not re.fullmatch(
        r"v?[0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9][a-zA-Z0-9.+-]*)?", version
    ):
        raise ValueError("Fusor requires a pinned version (--ak version=X.Y.Z)")
    return version.removeprefix("v")


def install_command(version: str, local_archive: str | None) -> str:
    version = pinned_version(version)
    if local_archive is None:
        source = f"version={version}\n" + _DOWNLOAD
        verify = _VERIFY
    elif isinstance(local_archive, str) and local_archive:
        # Hash and extract the same private copy even if the source is replaced.
        source = f'cp -- {shlex.quote(local_archive)} "$archive"'
        verify = ""
    else:
        raise ValueError("local_archive must name a tar.gz file in the container")

    return f"""set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
archive="$tmp/fusor.tar.gz"
{source}
digest=$(sha256sum < "$archive")
digest=${{digest%% *}}
{verify}
tar -xOzf "$archive" fusor > "$tmp/fusor"
install -m 755 "$tmp/fusor" /installed-agent/fusor
printf '%s\\n' "$digest" > "$tmp/archive.sha256"
install -m 644 "$tmp/archive.sha256" {ARCHIVE_SHA256}
"""


# The release manifest lists several targets. Only check the exact archive name.
_DOWNLOAD = """
case "$(uname -m)" in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) echo "Unsupported Fusor architecture: $(uname -m)" >&2; exit 1 ;;
esac
name="fusor-$version-$arch-unknown-linux-gnu.tar.gz"
base="https://github.com/ccf/fusor-code/releases/download/v$version"
curl -fsSL -o "$archive" "$base/$name"
curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
"""

_VERIFY = """
want=
while read -r checksum file; do
    if [ "$file" = "$name" ]; then want=$checksum; fi
done < "$tmp/SHA256SUMS"
if [ -z "$want" ] || [ "$digest" != "$want" ]; then
    echo "Missing or incorrect checksum for $name in SHA256SUMS" >&2
    exit 1
fi
"""

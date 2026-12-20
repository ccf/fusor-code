"""Build the install command for Harbor's Linux task container."""

import re
import shlex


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
    elif isinstance(local_archive, str) and local_archive:
        source = f"archive={shlex.quote(local_archive)}"
    else:
        raise ValueError("local_archive must name a tar.gz file in the container")

    return f"""set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{source}
tar -xOzf "$archive" fusor > "$tmp/fusor"
install -m 755 "$tmp/fusor" /installed-agent/fusor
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
archive="$tmp/$name"
curl -fsSL -o "$archive" "$base/$name"
curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
want=
while read -r digest file; do
    if [ "$file" = "$name" ]; then want=$digest; fi
done < "$tmp/SHA256SUMS"
got=$(sha256sum "$archive")
if [ "${got%% *}" != "$want" ]; then
    echo "Missing or incorrect checksum for $name in SHA256SUMS" >&2
    exit 1
fi
"""

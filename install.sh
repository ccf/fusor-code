#!/bin/sh
# Installs the fusor binary from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/ccf/fusor-code/main/install.sh | sh
#
# FUSOR_VERSION      the version to install, such as 0.1.0 (default: the latest release).
#                    On an Intel Mac, only 0.1.0 has a build.
# FUSOR_INSTALL_DIR  where to put the binary (default: $HOME/.local/bin)
set -eu

repo="ccf/fusor-code"
dir="${FUSOR_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
  echo "install.sh: $*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "this script needs $1"
}

need curl
need tar
need uname

case "$(uname -s)" in
  Darwin) os="apple-darwin" ;;
  Linux) os="unknown-linux-gnu" ;;
  *) fail "Fusor runs on macOS and Linux only" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch="aarch64" ;;
  x86_64 | amd64) arch="x86_64" ;;
  *) fail "no build for $(uname -m)" ;;
esac
target="$arch-$os"

version="${FUSOR_VERSION:-}"
# Only 0.1.0 has an Intel macOS build. Refuse anything else before downloading.
if [ "$target" = "x86_64-apple-darwin" ] && [ "$version" != "0.1.0" ]; then
  fail "Fusor 0.1.0 was the last version with an Intel macOS build.
To install it, set FUSOR_VERSION=0.1.0 and run this script again.
To build the latest version from source, run cargo install fusor-code --locked."
fi
if [ -z "$version" ]; then
  # The latest release's address ends in its tag.
  latest="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")" ||
    fail "cannot reach GitHub"
  version="${latest##*/v}"
fi
case "$version" in
  "" | *[!0-9A-Za-z.+-]*) fail "cannot tell which version to install: set FUSOR_VERSION" ;;
esac

archive="fusor-$version-$target.tar.gz"
base="https://github.com/$repo/releases/download/v$version"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading fusor $version for $target"
curl -fsSL -o "$tmp/$archive" "$base/$archive" || fail "no $archive in release v$version"
curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" || fail "no SHA256SUMS in release v$version"

want="$(awk -v f="$archive" '$2 == f { print $1 }' "$tmp/SHA256SUMS")"
[ -n "$want" ] || fail "$archive is not listed in SHA256SUMS"
if command -v sha256sum >/dev/null 2>&1; then
  got="$(sha256sum "$tmp/$archive" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  got="$(shasum -a 256 "$tmp/$archive" | awk '{ print $1 }')"
else
  fail "this script needs sha256sum or shasum"
fi
[ "$got" = "$want" ] || fail "checksum mismatch for $archive: expected $want, got $got"

tar -xzf "$tmp/$archive" -C "$tmp" fusor
mkdir -p "$dir"
# Move into place in one step, so a running fusor is never half-replaced.
mv "$tmp/fusor" "$dir/.fusor.new.$$"
chmod 755 "$dir/.fusor.new.$$"
mv "$dir/.fusor.new.$$" "$dir/fusor"

# A binary that cannot start here (an older glibc, a noexec mount) is not an install.
installed="$("$dir/fusor" --version)" || fail "installed $dir/fusor, but it does not run on this machine"
echo "Installed $installed to $dir/fusor"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH to run it as 'fusor'." ;;
esac

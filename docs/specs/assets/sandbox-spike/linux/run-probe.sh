#!/bin/sh
# Runs inside a Linux container as the user under test. Expects the prototype
# at /opt/spike/fusor-sbx and probe.sh at /opt/spike/probe.sh.
set -u
W=$(mktemp -d)
mkdir -p "$W/task" "$W/cache" "$W/outside"
echo in > "$W/task/input.txt"
echo pkg > "$W/cache/pkg.txt"
echo secret > "$W/outside/secret.txt"
cp /opt/spike/probe.sh "$W/task/"
echo "user: $(id -un) uid=$(id -u); bwrap: $(bwrap --version 2>&1)"
cd "$W/task" || exit 1
/opt/spike/fusor-sbx run --task . --cache ../cache --allow example.com -- \
  /bin/sh ./probe.sh "$W/cache" "$W/outside" example.com example.net
echo "exit=$?"

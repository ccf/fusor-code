#!/bin/sh
# Harness env carries a canary key; the sandboxed command looks for it in /proc.
mkdir -p /tmp/t && cd /tmp/t && cp /opt/spike/probe.sh . 2>/dev/null
FAKE_PROVIDER_KEY=canary-7f3a /opt/spike/fusor-sbx run --task /tmp/t -- /bin/sh -c 'n=$(ls -d /proc/[0-9]* | wc -l); hits=$(grep -l canary-7f3a /proc/[0-9]*/environ 2>/dev/null | tr "\n" " "); echo "visible pids=$n; canary found in: ${hits:-none}"'

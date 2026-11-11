#!/bin/sh
# Runs as the unprivileged user "podman" inside the outer container.
podman load -q -i /img.tar >/dev/null || exit 1
echo "podman: $(podman --version); rootless: $(podman info --format '{{.Host.Security.Rootless}}'); $(podman info 2>/dev/null | grep -i -E 'seccompProfilePath|seccompEnabled' | tr -s ' ' | tr '\n' ' ')"
echo "=== rootless podman, defaults, user ubuntu"
podman run --rm -v /opt/spike:/opt/spike:ro -u ubuntu docker.io/library/fusor-spike18-ubuntu:24.04 /opt/spike/run-probe.sh 2>&1 | grep -v '^proxy:'
echo "=== rootless podman, defaults, FUSOR_SBX_PROC=bind"
podman run --rm -e FUSOR_SBX_PROC=bind -v /opt/spike:/opt/spike:ro -u ubuntu docker.io/library/fusor-spike18-ubuntu:24.04 /opt/spike/run-probe.sh 2>&1 | grep -v '^proxy:' | grep -E 'user:|bwrap:|FAIL|probe:|exit='
echo "=== rootless podman, defaults, root in container"
podman run --rm -v /opt/spike:/opt/spike:ro docker.io/library/fusor-spike18-ubuntu:24.04 /opt/spike/run-probe.sh 2>&1 | grep -v '^proxy:' | grep -E 'user:|bwrap:|FAIL|probe:|exit='

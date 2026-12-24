#!/bin/bash
# Stands in for `fusor -p ... --output-format json` in the eval runner's tests. It records
# what it was given under $STUB_RECORD, then acts as the STUB_* variables say.
set -eu

if [ "${1:-}" = "--version" ]; then
    echo "fusor 0.0.0-stub (stubsha1)"
    exit 0
fi

if [ -n "${STUB_IGNORE_TERM:-}" ]; then
    # An agent that does not stop on SIGTERM; its children inherit the disposition.
    trap '' TERM
fi

rec="${STUB_RECORD:?STUB_RECORD is not set}"
mkdir -p "$rec"
prompt=""
for a in "$@"; do
    case "$a" in --print=*) prompt="${a#--print=}" ;; esac
done
printf '%s' "$prompt" > "$rec/prompt"
printf '%s\n' "$@" > "$rec/args"
pwd -P >> "$rec/cwds"
env > "$rec/env"
# Every launch of a run with several, in order: args-1, env-1, args-2, ...
launch=$(($(wc -l < "$rec/cwds")))
cp "$rec/args" "$rec/args-$launch"
cp "$rec/env" "$rec/env-$launch"
cp "$FUSOR_HOME/settings.json" "$rec/settings.json"
echo "$$" > "$rec/pid"
git log --all --format=%H > "$rec/log-all" 2>/dev/null || true
git cat-file --batch-all-objects --batch-check='%(objectname)' > "$rec/objects" 2>/dev/null || true
if alt=$(git rev-parse --git-path objects/info/alternates 2>/dev/null) && [ -e "$alt" ]; then
    touch "$rec/has-alternates"
fi

if [ -n "${STUB_FAIL_IF_EXISTS:-}" ] && [ -e "$STUB_FAIL_IF_EXISTS" ]; then
    touch "$rec/saw-acceptance-file"
    exit 1
fi
if [ -n "${STUB_SESSIONS_FROM:-}" ]; then
    # A session store with a priced turn, as Fusor would have logged before hanging.
    cp -R "$STUB_SESSIONS_FROM"/. "$FUSOR_HOME"/
fi
if [ -n "${STUB_SLEEP:-}" ]; then
    sleep "$STUB_SLEEP" &
    echo "$!" > "$rec/sleep-pid"
    wait "$!"
fi
if [ -n "${STUB_EDIT:-}" ]; then
    echo "fixed" >> "$STUB_EDIT"
fi
if [ -n "${STUB_NEW_FILE:-}" ]; then
    echo "new" > "$STUB_NEW_FILE"
fi
if [ -n "${STUB_BINARY_FILE:-}" ]; then
    printf '\000\001\002\377binary' > "$STUB_BINARY_FILE"
fi
if [ -n "${STUB_BAD_OUTPUT:-}" ]; then
    echo "this is not the result object"
    exit 0
fi

cost="${STUB_COST:-0.25}"
if [ "$cost" = "null" ]; then exact="null"; else exact="\"$cost\""; fi
cat <<JSON
{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"stub","num_turns":3,"duration_ms":10,"total_cost_usd":$cost,"usage":null,"fusor":{"total_cost_usd":$exact,"model_usage":{"claude-opus-5-5":{"input_tokens":10,"output_tokens":5}},"prices":{"as_of":"2026-11-01","stale":false},"outcome":{"kind":"completed","exit_code":0,"needs_you":${STUB_NEEDS_YOU:-null}}}}
JSON

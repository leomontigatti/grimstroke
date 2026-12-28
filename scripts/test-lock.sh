#!/bin/sh
# Runs a heavy command (clippy or the tests over the whole crate) under one lock for the
# whole laptop, shared with the other projects on it, so sessions queue instead of
# running it out of memory side by side. The lock's path and STACK_LOCK_HELD are what
# those projects use: changed here alone, they stop queueing with this one.
# With the lock held it also waits for free memory, since what runs outside the lock
# (dev servers, type checks, browsers) takes some too.
# Usage: sh scripts/test-lock.sh cargo test --locked
min_available_kb=3000000
# The TEST_LOCK_* settings are for this script's own test.
lock=${TEST_LOCK_FILE:-/tmp/stack-vitest.lock}
meminfo=${TEST_LOCK_MEMINFO:-/proc/meminfo}
wait_seconds=${TEST_LOCK_WAIT_SECONDS:-900}

# Inside a locked run, waiting would be for this run's own lock: STACK_LOCK_HELD is the
# script that holds it, gone once that run ends. CI has no other session.
if kill -0 "$STACK_LOCK_HELD" 2>/dev/null || [ -n "$CI" ]; then
  exec "$@"
fi

started=$(date +%s)
waited() { echo $(($(date +%s) - started)); }

exec 9>>"$lock"
flock -n -E 75 9
status=$?
if [ "$status" -eq 75 ]; then
  echo "test-lock: another run holds $lock; waiting up to ${wait_seconds}s for it" >&2
  flock -w "$wait_seconds" -E 75 9
  status=$?
  if [ "$status" -eq 75 ]; then
    echo "test-lock: gave up after ${wait_seconds}s: another run still holds $lock, and this command did not run. Rerun once it ends; fuser $lock shows its processes." >&2
    exit 75
  fi
  [ "$status" -eq 0 ] && echo "test-lock: got $lock after $(waited)s" >&2
fi
if [ "$status" -ne 0 ]; then
  echo "test-lock: flock failed on $lock (exit $status), so this command did not run" >&2
  exit "$status"
fi

available_kb() { awk '/^MemAvailable:/ { print $2 }' "$meminfo"; }
short_of_memory=
while [ "$(available_kb)" -lt "$min_available_kb" ]; do
  if [ "$(waited)" -ge "$wait_seconds" ]; then
    echo "test-lock: gave up after ${wait_seconds}s: under $((min_available_kb / 1000)) MB of memory is available, and this command did not run. Stop what uses it (a dev server, another session's browser), then rerun." >&2
    exit 75
  fi
  if [ -z "$short_of_memory" ]; then
    short_of_memory=1
    echo "test-lock: $(($(available_kb) / 1000)) MB of memory is available; waiting for $((min_available_kb / 1000)) MB, up to ${wait_seconds}s in all" >&2
  fi
  sleep 2 9>&-
done
[ -n "$short_of_memory" ] && echo "test-lock: enough memory after $(waited)s" >&2

# The command runs without the lock's descriptor, so a process it leaves behind
# cannot keep the lock once this script exits.
STACK_LOCK_HELD=$$ "$@" 9>&-

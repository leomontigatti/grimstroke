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

short_of_memory=
while :; do
  available_kb=$(awk '/^MemAvailable:/ { print $2 }' "$meminfo" 2>/dev/null)
  if [ -z "$available_kb" ]; then
    echo "test-lock: $meminfo gives no MemAvailable, so this command starts without the memory check" >&2
    break
  fi
  if [ "$available_kb" -ge "$min_available_kb" ]; then
    [ -n "$short_of_memory" ] && echo "test-lock: enough memory after $(waited)s" >&2
    break
  fi
  if [ "$(waited)" -ge "$wait_seconds" ]; then
    echo "test-lock: gave up after ${wait_seconds}s: under $((min_available_kb / 1000)) MB of memory is available, and this command did not run. Stop what uses it (a dev server, another session's browser), then rerun." >&2
    exit 75
  fi
  if [ -z "$short_of_memory" ]; then
    short_of_memory=1
    echo "test-lock: $((available_kb / 1000)) MB of memory is available; waiting for $((min_available_kb / 1000)) MB, up to ${wait_seconds}s in all" >&2
  fi
  sleep 2 9>&-
done

# A signal to the group also reaches what these functions run, and a scan cut short would miss
# processes: the two scans ignore signals, and `running` starts no process.

# The given processes and all that descend from them, each once, on one line.
with_descendants() (
  trap '' HUP INT QUIT TERM
  ps -eo pid=,ppid= | awk -v roots="$*" '
    function visit(pid, list, count, i) {
      if (seen[pid]++) return
      printf "%s%s", separator, pid
      separator = " "
      count = split(children[pid], list, " ")
      for (i = 1; i <= count; i++) visit(list[i])
    }
    { children[$2] = children[$2] " " $1 }
    END { count = split(roots, root, " "); for (i = 1; i <= count; i++) visit(root[i]) }'
)

# The processes of a list whose value in a `ps` column does not match a pattern.
except() (
  trap '' HUP INT QUIT TERM
  ps -o "pid=,$1=" -p "$3" | awk -v pattern="$2" '$2 !~ pattern { print $1 }'
)

# Whether one of the given processes still runs. A zombie has ended.
running() {
  for pid; do
    { read -r stat <"/proc/$pid/stat"; } 2>/dev/null || continue
    case ${stat##*") "} in
    Z*) ;;
    *) return 0 ;;
    esac
  done
  return 1
}

# A signal can come to this script alone (a `kill`) or to its whole process group (`timeout`,
# a terminal's Ctrl-C), and a shell cannot tell which. The probe can: it does nothing in the
# same group, so only a signal to the group ends it, and then a new one takes its place. It
# ends with this script.
probe=
keep_probe() {
  running $probe && return
  env --default-signal=INT,QUIT tail --pid=$$ -f /dev/null </dev/null >/dev/null 2>&1 9>&- &
  probe=$!
}
keep_probe

# Passes a signal on to all the command started that did not get it, since ending the command
# alone is not enough: `cargo` runs its work in children, which outlive it. A second one cuts
# short the cleanup of a process that handles the first. STACK_LOCK_HELD marks what the
# command started, so it finds a process whose parent has ended too.
command=
signalled=
handled=
group=$(($(ps -o pgid= -p $$)))
pass_on() {
  interrupted=1
  command=${command:-$!}
  [ "$command" != "$probe" ] || exit 75
  # `timeout` signals this script first and the group right after. The second signal runs this
  # inside the first one's sleep, or after it: one of the two passes covers both. `to_group` is
  # local, so a pass run inside another leaves the outer one's alone.
  sleep 0.1 9>&-
  local to_group=
  if ! running "$probe"; then
    [ "$handled" != "$probe $1" ] || return
    handled="$probe $1"
    to_group=1
  fi
  marked=$(
    trap '' HUP INT QUIT TERM
    grep -lzsxF "STACK_LOCK_HELD=$$" /proc/[0-9]*/environ | cut -d/ -f3
  )
  signalled=$(with_descendants "$command" $signalled $marked)
  missed=$signalled
  [ -z "$to_group" ] || missed=$(except pgid "^$group$" "$signalled")
  kill -s "$1" $missed 2>/dev/null
  # What ignores the signal may never end, so it is not waited for: `nohup` ignores HUP, and a
  # shell's background job INT and QUIT. TERM is waited for: what ignores it is still at work.
  case $1 in
  HUP) ignores='[13579bdf]$' ;;
  INT | QUIT) ignores='[2367abef]$' ;;
  *) return ;;
  esac
  signalled=$(except ignored "$ignores" "$signalled")
}
trap 'pass_on HUP' HUP
trap 'pass_on TERM' TERM
trap 'pass_on INT' INT
trap 'pass_on QUIT' QUIT

# The command runs without the lock's descriptor, so a process it leaves behind cannot
# keep the lock once this script exits. It runs in the background, since a shell handles
# no signal while it waits for a foreground command. There a shell would give it an empty
# input and have it ignore Ctrl-C, which descriptor 8 and `env` undo.
# SIGKILL cannot be passed on: it frees the lock at once while the command goes on, so
# end the command too.
exec 8<&0
env --default-signal=INT,QUIT STACK_LOCK_HELD=$$ "$@" <&8 8<&- 9>&- &
command=$!
exec 8<&-

# A signal interrupts `wait`, whose status is then the signal's: the next one has the command's,
# or 127 when the command had ended by then and the first already gave its own.
status=
while :; do
  interrupted=
  keep_probe
  wait "$command"
  waited_status=$?
  [ -n "$status" ] && [ "$waited_status" -eq 127 ] || status=$waited_status
  [ -n "$interrupted" ] && [ "$waited_status" -gt 128 ] || break
done
# What was signalled may still be cleaning up.
while running $signalled; do
  keep_probe
  sleep 0.1
done
kill "$probe" 2>/dev/null
exit "$status"

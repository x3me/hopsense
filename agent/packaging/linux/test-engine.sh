#!/bin/sh
# Nexthop's engine (design/engine.md) as the plugin runs it: the agent
# built with brand/nexthop-engine.toml, in a fresh HOME that already holds
# the plugin's earlier engine's folders. Asserts its own state folder, the
# earlier folders untouched, no desktop file written, the yield to a
# running HopSense agent at start and while running (exit 4 and
# yielded.json), exit 3 for a second engine, and the refused commands.
#
#   sh probe/agent/packaging/linux/test-engine.sh <engine> [<hopsense-agent>]
#
# The HopSense agent, when given, is the one the engine gives way to, run
# headless in the same HOME; without it, flock(1) holds HopSense's lock the
# way an agent does, its pid written in. A running engine asks once a
# minute, so the second case takes up to 75 s.
set -eu
engine=${1:?path to a built engine (HOPSENSE_BRAND=nexthop-engine)}
engine=$(cd "$(dirname "$engine")" && pwd)/$(basename "$engine")
hopsense=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
if [ -n "$hopsense" ]; then
  hopsense=$(cd "$(dirname "$hopsense")" && pwd)/$(basename "$hopsense")
fi

tmp=$(mktemp -d)
# Under the name the plugin gives it: the help and the hints say the
# command as it was started.
mkdir -p "$tmp/bin"
cp "$engine" "$tmp/bin/nexthop-engine"
engine=$tmp/bin/nexthop-engine
notices=$here/../../../THIRD-PARTY-LICENSES.txt
pids=
cleanup() {
  for p in $pids; do kill "$p" 2>/dev/null || true; done
  sleep 0.2
  rm -rf "$tmp"
}
trap cleanup EXIT
export HOME="$tmp/home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_DATA_HOME="$HOME/.local/share"
export XDG_STATE_HOME="$HOME/.local/state"
export XDG_RUNTIME_DIR="$tmp/run"
# No session bus: a tray, if one started, says so in the log.
unset DBUS_SESSION_BUS_ADDRESS
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
state=$XDG_STATE_HOME/nexthop-engine
hs_lock=$XDG_STATE_HOME/hopsense/agent.lock

fail() { echo "FAIL: $*" >&2; [ -f "$state/agent.log" ] && tail -20 "$state/agent.log" >&2; exit 1; }
ok() { echo "ok: $*"; }

"$engine" --version | grep -q '^Nexthop ' || fail "the binary is not Nexthop's engine: $("$engine" --version)"

# The plugin's earlier engine, as a 0.2.74 home has it: its own history in
# its own schema, and its live files in memory.
mkdir -p "$XDG_STATE_HOME/nexthop" "$XDG_DATA_HOME/nexthop" "$XDG_RUNTIME_DIR/nexthop"
head -c 65536 /dev/urandom > "$XDG_STATE_HOME/nexthop/history.db"
echo '{"version":"0.2.74"}' > "$XDG_STATE_HOME/nexthop/live.json"
echo '{}' > "$XDG_STATE_HOME/nexthop/recent.json"
echo 'x' > "$XDG_DATA_HOME/nexthop/settings.json"
echo '{}' > "$XDG_RUNTIME_DIR/nexthop/live.json"
old() {
  find "$XDG_STATE_HOME/nexthop" "$XDG_DATA_HOME/nexthop" "$XDG_RUNTIME_DIR/nexthop" \
    -exec stat -c '%n %s %Y %a' {} \; -type f -exec sha256sum {} \; | sort
}
before=$(old)

# Wait for a condition, up to $1 seconds.
wait_for() {
  n=$(( $1 * 10 )); shift
  while [ "$n" -gt 0 ]; do
    if "$@"; then return 0; fi
    sleep 0.1; n=$((n - 1))
  done
  return 1
}
running() { kill -0 "$1" 2>/dev/null; }
gone() { ! kill -0 "$1" 2>/dev/null; }
holds() { [ -s "$1/agent.lock" ] && [ "$(cat "$1/agent.lock")" = "$2" ]; }

# Hold HopSense's lock: the real agent, or flock(1) with its pid written in.
start_hopsense() {
  if [ -n "$hopsense" ]; then
    "$hopsense" run --headless > "$tmp/hopsense.out" 2>&1 &
    hs=$!
    wait_for 20 holds "$XDG_STATE_HOME/hopsense" "$hs" || fail "HopSense did not take its lock"
  else
    mkdir -p "$(dirname "$hs_lock")"
    # -o: the lock stays with flock alone, so stopping it lets go; its
    # child only waits for it to end.
    sh -c 'echo $$ > "$1"; exec flock -o -x "$1" sh -c "while kill -0 \$PPID 2>/dev/null; do sleep 1; done"' _ "$hs_lock" &
    hs=$!
    wait_for 10 holds "$XDG_STATE_HOME/hopsense" "$hs" || fail "flock did not write its pid"
    # flock takes the lock after the pid is written: wait for the table.
    wait_for 10 grep -q " FLOCK .* WRITE $hs " /proc/locks || fail "flock did not take the lock"
  fi
  pids="$pids $hs"
}
stop_hopsense() {
  kill "$hs" 2>/dev/null || true
  wait_for 20 gone "$hs" || fail "HopSense did not stop"
  wait "$hs" 2>/dev/null || true
}
record_says() { grep -q "\"when\":\"$1\"" "$state/yielded.json" && grep -q '"to":"HopSense"' "$state/yielded.json"; }

# 1. Nothing else runs: the engine starts, in its own folder, headless.
"$engine" run > "$tmp/engine1.out" 2>&1 &
e1=$!
pids="$pids $e1"
wait_for 20 holds "$state" "$e1" || fail "the engine did not take its own lock in $state"
running "$e1" || fail "the engine exited at start"
[ "$(stat -c %a "$state")" = 700 ] || fail "$state is not 0700"
[ ! -e "$state/yielded.json" ] || fail "a record with nothing to give way to"
[ ! -e "$XDG_STATE_HOME/hopsense" ] || fail "asking created HopSense's folder"
# Its live files in memory, under its own name; no tray icon to offer.
wait_for 30 test -s "$XDG_RUNTIME_DIR/nexthop-engine/live.json" || fail "no live.json in $XDG_RUNTIME_DIR/nexthop-engine"
timeout 10 "$engine" stream --v 1 live > "$tmp/stream.out" 2>&1 || true
grep -q '"tray_icon":null' "$tmp/stream.out" || fail "the live document offers a tray icon: $(head -c 300 "$tmp/stream.out")"
if grep -q 'tray:' "$state/agent.log" "$tmp/engine1.out"; then fail "run without --headless started a tray"; fi
ok "starts in $state, headless, live files in memory, no tray icon offered"

# 2. A second engine: the lock's own answer, 3, before any yield; its
# program's retries say so once, as a warning.
for try in 1 2 3; do
  set +e
  "$engine" run --headless > "$tmp/engine2.out" 2>&1
  code=$?
  set -e
  [ "$code" -eq 3 ] || fail "a second engine exited $code, not 3 (try $try)"
done
[ "$(grep -c 'already running' "$state/agent.log")" -eq 1 ] || fail "the busy lock was said $(grep -c 'already running' "$state/agent.log") times in three retries"
grep 'already running' "$state/agent.log" | grep -q ' WARN ' || fail "the busy lock is not a warning: $(grep 'already running' "$state/agent.log")"
ok "a second engine exits 3, said once as a warning over three retries"

# 3. HopSense starts while the engine runs: within a minute it stops, 4.
start_hopsense
wait_for 75 gone "$e1" || fail "the engine did not give way within 75 s"
set +e
wait "$e1"
code=$?
set -e
[ "$code" -eq 4 ] || fail "the engine gave way with $code, not 4"
record_says running || fail "yielded.json: $(cat "$state/yielded.json" 2>&1)"
grep -q "\"pid\":$hs[,}]" "$state/yielded.json" || fail "the record names another pid: $(cat "$state/yielded.json")"
grep -q "Nexthop's engine stops" "$state/agent.log" || fail "no line in the log"
ok "gives way while running: exit 4, $(cat "$state/yielded.json")"

# 4. HopSense still runs: the engine does not start.
set +e
"$engine" run --headless > "$tmp/engine3.out" 2>&1
code=$?
set -e
[ "$code" -eq 4 ] || fail "a start beside HopSense exited $code, not 4"
record_says start || fail "yielded.json: $(cat "$state/yielded.json" 2>&1)"
ok "does not start beside HopSense: exit 4"

# 5. HopSense gone: the engine starts again and takes the record away;
# a stop is 0.
stop_hopsense
"$engine" run --headless > "$tmp/engine4.out" 2>&1 &
e4=$!
pids="$pids $e4"
wait_for 20 holds "$state" "$e4" || fail "the engine did not start after HopSense stopped"
wait_for 5 test ! -e "$state/yielded.json" || fail "the record outlived a start"
kill "$e4"
set +e
wait "$e4"
code=$?
set -e
[ "$code" -eq 0 ] || fail "a stopped engine exited $code, not 0"
ok "starts again once HopSense stopped; the record is gone; a stop is 0"

# 5b. Killed, not asked (a shell reload's Process destructor): the next
# start takes the lock, the history reads and the live file is whole.
"$engine" run --headless > "$tmp/engine5.out" 2>&1 &
e5=$!
pids="$pids $e5"
wait_for 20 holds "$state" "$e5" || fail "the engine did not start"
sleep 12
kill -KILL "$e5"
wait "$e5" 2>/dev/null || true
"$engine" run --headless > "$tmp/engine6.out" 2>&1 &
e6=$!
pids="$pids $e6"
wait_for 20 holds "$state" "$e6" || fail "the engine did not start after a kill"
"$engine" query --v 1 --window 1h > "$tmp/query.out" 2>&1 || fail "the history after a kill: $(cat "$tmp/query.out")"
wait_for 30 test -s "$XDG_RUNTIME_DIR/nexthop-engine/live.json" || fail "no live.json after a kill"
timeout 10 "$engine" stream --v 1 live > "$tmp/stream2.out" 2>&1 || true
grep -q '^live {' "$tmp/stream2.out" || fail "the live document after a kill: $(head -c 300 "$tmp/stream2.out")"
kill "$e6"
wait "$e6" 2>/dev/null || true
ok "killed, the next start takes the lock, reads the history and writes a whole live file"

# 5c. Bound to its program (`--with-parent`): the shell dies abruptly,
# the engine is not touched; it ends by itself, and the next shell's
# engine, an updated build elsewhere, starts with nothing cleaned up.
fresh_holder() { # a living engine, other than $1, holds the lock
  p=$(cat "$state/agent.lock" 2>/dev/null) || return 1
  [ -n "$p" ] && [ "$p" != "$1" ] && kill -0 "$p" 2>/dev/null
}
last=$(cat "$state/agent.lock")
sh -c '"$1" run --headless --with-parent --parent-pid $$ > "$2" 2>&1 & wait' _ "$engine" "$tmp/bound1.out" &
shell1=$!
pids="$pids $shell1"
wait_for 20 fresh_holder "$last" || fail "the bound engine did not start"
bound1=$(cat "$state/agent.lock")
pids="$pids $bound1"
kill -KILL "$shell1"
wait "$shell1" 2>/dev/null || true
wait_for 15 gone "$bound1" || fail "the engine outlived its shell"
grep -q "has ended; the engine stops" "$state/agent.log" || fail "no line for the parent's end"
mkdir -p "$tmp/new"
cp "$engine" "$tmp/new/nexthop-engine"
sh -c '"$1" run --headless --with-parent --parent-pid $$ > "$2" 2>&1 & wait' _ "$tmp/new/nexthop-engine" "$tmp/bound2.out" &
shell2=$!
pids="$pids $shell2"
wait_for 20 fresh_holder "$bound1" || fail "the next shell's engine did not start: $(cat "$tmp/bound2.out")"
bound2=$(cat "$state/agent.lock")
pids="$pids $bound2"
engines() { # engines of this test running, by their command lines
  n=0
  for c in /proc/[0-9]*/cmdline; do
    # Not anchored: under binfmt emulation the interpreter comes first.
    if tr '\0' ' ' < "$c" 2>/dev/null | grep -q "$tmp/[a-z]*/nexthop-engine run"; then n=$((n + 1)); fi
  done
  echo "$n"
}
[ "$(engines)" -eq 1 ] || fail "$(engines) engines run, not one"
kill -KILL "$shell2"
wait "$shell2" 2>/dev/null || true
wait_for 15 gone "$bound2" || fail "the new engine outlived its shell"
ok "its shell killed, the engine ends by itself; the next shell's new build starts, alone"

# 5d. The shell dies before the engine first looks: adopted by init or a
# subreaper, the engine finds a parent that is not the one named, and
# ends (5) before taking its lock. Its exit status is its adopter's to
# read; agent/tests/parent_pid.rs reads it as a subreaper.
last=$(cat "$state/agent.lock")
lines=$(wc -l < "$state/agent.log")
sh -c 'shell=$$
( while kill -0 "$shell" 2>/dev/null; do sleep 0.02; done
  exec sh -c '"'"'echo $$ > "$1"; shift; exec "$@"'"'"' _ "$2" "$1" run --headless --with-parent --parent-pid "$shell" ) &
exit 0' _ "$engine" "$tmp/early.pid" &
early_shell=$!
wait "$early_shell" 2>/dev/null || true
wait_for 20 test -s "$tmp/early.pid" || fail "the early engine never started"
early=$(cat "$tmp/early.pid")
wait_for 20 gone "$early" || fail "an engine adopted before it looked kept running"
[ "$(cat "$state/agent.lock")" = "$last" ] || fail "an engine adopted before it looked took the lock"
tail -n +"$((lines + 1))" "$state/agent.log" | grep -q "is gone" || fail "no line for a parent gone before the engine looked"
ok "its shell gone before it looked, the engine ends before its lock"

# 6. A desktop install's commands are refused, and write nothing.
for cmd in "autostart install" "autostart install --server" "open" "uninstall --yes" "skill install"; do
  set +e
  # shellcheck disable=SC2086 # the words are the command's arguments
  "$engine" $cmd > "$tmp/cmd.out" 2>&1
  code=$?
  set -e
  [ "$code" -eq 2 ] || fail "$cmd exited $code, not 2: $(cat "$tmp/cmd.out")"
  grep -q "Nexthop's engine" "$tmp/cmd.out" || fail "$cmd: $(cat "$tmp/cmd.out")"
done
set +e
"$engine" settings set tray_icon off > "$tmp/cmd.out" 2>&1
code=$?
set -e
[ "$code" -ne 0 ] && grep -q 'no tray icon' "$tmp/cmd.out" || fail "settings set tray_icon: $code $(cat "$tmp/cmd.out")"
for f in "$XDG_CONFIG_HOME/systemd" "$XDG_CONFIG_HOME/autostart" "$XDG_DATA_HOME/applications" \
    "$XDG_DATA_HOME/icons" "$HOME/.local/bin" "$HOME/.claude" "$HOME/.omarchy-shell.json"; do
  [ ! -e "$f" ] || fail "$f was written"
done
[ -d "$state" ] || fail "uninstall took the folder"
ok "autostart, open, uninstall, skill install and the tray icon refused; no desktop file anywhere"

# 7. Every word it said is its own: no HopSense prompt in its output,
# its log or its help.
"$engine" --help > "$tmp/help.out" 2>&1
for sub in $(awk '/^Commands:/{f=1;next} /^$/{f=0} f{print $1}' "$tmp/help.out"); do
  "$engine" "$sub" --help >> "$tmp/help.out" 2>&1 || true
done
grep -q 'Usage: nexthop-engine' "$tmp/help.out" || fail "the help names another command"
if grep -h 'HopSense\|hopsense-agent' "$tmp"/engine*.out "$tmp/cmd.out" "$tmp/stream.out" \
    "$tmp/help.out" "$state/agent.log" | grep -v 'HopSense is running'; then
  fail "the engine said HopSense where its own name belongs"
fi
ok "its output, log and help say Nexthop"

# 7b. The licences travel inside it: ours, then the notices whole.
"$engine" licenses > "$tmp/licenses.out"
head -1 "$tmp/licenses.out" | grep -q '^MIT License' || fail "licenses does not start with MIT's"
grep -q 'Apache License' "$tmp/licenses.out" || fail "no Apache 2.0 text"
if [ -f "$notices" ]; then
  tail -c "$(wc -c < "$notices")" "$tmp/licenses.out" | cmp -s - "$notices" || fail "the notices are not the repository's, whole"
fi
ok "licenses prints MIT, Apache 2.0 and the notices"

# 8. The earlier engine's folders, byte for byte.
[ "$(old)" = "$before" ] || { echo "$before" > "$tmp/before"; old > "$tmp/after"; diff "$tmp/before" "$tmp/after" >&2 || true; fail "the earlier engine's folders changed"; }
[ ! -e "$XDG_RUNTIME_DIR/nexthop/recent.json" ] || fail "the runtime folder of the earlier engine was written"
ok "the earlier engine's folders untouched"
echo "test-engine: all passed"

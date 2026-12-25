#!/bin/sh
# Exercise install.sh the way CI can: a fresh HOME, XDG variables pointing
# into it, a fake `systemctl` first on PATH that records what it was asked,
# and the real agent binary. Asserts the binaries, the unit, the desktop
# entry, the icons and the systemctl calls, then `autostart remove`.
#
#   sh probe/agent/packaging/linux/test-install.sh probe/target/debug/hopsense-agent
set -eu
agent=${1:?path to a built hopsense-agent}
agent=$(cd "$(dirname "$agent")" && pwd)/$(basename "$agent")
here=$(cd "$(dirname "$0")" && pwd)

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_DATA_HOME="$HOME/.local/share"
# The agent keeps its identity under XDG_STATE_HOME: left unset here, a test
# on a developer machine read that machine's real enrolment.
export XDG_STATE_HOME="$HOME/.local/state"
mkdir -p "$HOME" "$tmp/fakebin" "$tmp/stage"
unset HOPSENSE_BIN_DIR

# The fake manager: records every call, answers as a reachable one would.
cat > "$tmp/fakebin/systemctl" <<'FAKE'
#!/bin/sh
echo "$*" >> "$SYSTEMCTL_LOG"
case "$*" in
  *is-active*) echo active; exit 0 ;;
  *is-enabled*) echo enabled; exit 0 ;;
esac
exit 0
FAKE
chmod +x "$tmp/fakebin/systemctl"
export SYSTEMCTL_LOG="$tmp/systemctl.log"
: > "$SYSTEMCTL_LOG"
# Omarchy's shell, as `omarchy-shell` reaches it (agent/src/omarchy.rs): the
# bar's config in $HOME/.omarchy-shell.json, a tray with nothing pinned until
# a set. A list sent bare is refused, since `qs` takes one apart. Without
# this, a run on an Omarchy laptop would pin on its real bar.
cat > "$tmp/fakebin/omarchy-shell" <<'FAKE'
#!/bin/sh
echo "omarchy-shell $*" >> "$OMARCHY_LOG"
config="$HOME/.omarchy-shell.json"
[ -f "$config" ] || echo '{"version":1,"bar":{"layout":{"left":[],"center":[],"right":[{"id":"omarchy.tray"}]}}}' > "$config"
case "$1 $2" in
  "shell listShellConfig") cat "$config" ;;
  "shell setBarWidget")
    case "$5" in "["*) exit 1 ;; esac
    printf '{"version":1,"bar":{"layout":{"left":[],"center":[],"right":[{"id":"%s","%s":%s}]}}}\n' "$3" "$4" "$5" > "$config"
    echo ok ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$tmp/fakebin/omarchy-shell"
export OMARCHY_LOG="$tmp/omarchy.log"
: > "$OMARCHY_LOG"
# Deliberately NOT adding ~/.local/bin to PATH: the note about it must print.
export PATH="$tmp/fakebin:$PATH"

cp "$agent" "$tmp/stage/hopsense-agent"
printf '#!/bin/sh\nexit 0\n' > "$tmp/stage/hopsense-panel"
chmod +x "$tmp/stage/hopsense-panel"
cp "$here/install.sh" "$tmp/stage/install.sh"

out=$(cd "$tmp/stage" && sh ./install.sh 2>&1) || { echo "install.sh failed:"; echo "$out"; exit 1; }
echo "$out"

fail() { echo "FAIL: $1" >&2; exit 1; }
[ -x "$HOME/.local/bin/hopsense-agent" ] || fail "agent not installed"
[ -x "$HOME/.local/bin/hopsense-panel" ] || fail "panel not installed"
unit="$XDG_CONFIG_HOME/systemd/user/hopsense-agent.service"
[ -f "$unit" ] || fail "no unit at $unit"
grep -q "ExecStart=\"$HOME/.local/bin/hopsense-agent\" run" "$unit" || fail "unit does not start the installed agent: $(cat "$unit")"
grep -q 'PartOf=graphical-session.target' "$unit" || fail "unit is not bound to the graphical session"
entry="$XDG_DATA_HOME/applications/hopsense.desktop"
[ -f "$entry" ] || fail "no desktop entry at $entry"
grep -q "^Exec=$HOME/.local/bin/hopsense-agent open$" "$entry" || fail "entry does not start the installed agent and its panel: $(cat "$entry")"
for s in 16 32 64 128 256 512; do
  [ -s "$XDG_DATA_HOME/icons/hicolor/${s}x${s}/apps/hopsense.png" ] || fail "no ${s}px icon"
done
grep -q -- '--user daemon-reload' "$SYSTEMCTL_LOG" || fail "daemon-reload not requested"
grep -q -- '--user enable --now hopsense-agent.service' "$SYSTEMCTL_LOG" || fail "enable --now not requested"
echo "$out" | grep -q 'is not on your PATH' || fail "the PATH note did not print"
echo "$out" | grep -q 'enrol --link' || fail "the next step was not printed"

if command -v systemd-analyze >/dev/null 2>&1; then
  systemd-analyze --user verify "$unit" || fail "systemd-analyze verify rejected the unit"
fi

echo "$out" | grep -q 'not enrolled yet' || fail "a computer with no enrolment was not told so"

# A first install pins the icon to Omarchy's bar (2026-10-18).
bar="$HOME/.omarchy-shell.json"
grep -q '"pinned": *\[ *"io.hopsense.hopsense" *\]' "$bar" || fail "the icon was not pinned to Omarchy's bar: $(cat "$bar")"
echo "$out" | grep -q "pinned HopSense to Omarchy's bar" || fail "the pin was not reported"

# Idempotent: a second run over the first must not fail. The person
# unpinned the icon in between; a re-run leaves it unpinned.
echo '{"version":1,"bar":{"layout":{"left":[],"center":[],"right":[{"id":"omarchy.tray","pinned":[]}]}}}' > "$bar"
(cd "$tmp/stage" && sh ./install.sh >/dev/null 2>&1) || fail "second install.sh run failed"
grep -q '"pinned":\[\]' "$bar" || fail "a re-run pinned the icon again: $(cat "$bar")"

# An upgrade of an enrolled computer: no instruction to enrol again, and it
# says which service it is enrolled with (2026-09-13).
state=$("$HOME/.local/bin/hopsense-agent" status | sed -n 's/.*"state_dir": "\(.*\)".*/\1/p')
[ -f "$state/identity.json" ] || fail "no identity at $state"
sed -i 's|"device_id": null|"device_id": "d_TEST"|; s|"sink_url": null|"sink_url": "https://sink.example"|' "$state/identity.json"
out=$(cd "$tmp/stage" && sh ./install.sh 2>&1) || fail "upgrade install.sh run failed: $out"
echo "$out" | grep -q 'already enrolled as d_TEST with https://sink.example' || fail "an enrolled computer was not told so: $out"
if echo "$out" | grep -q 'enrol --link'; then fail "an enrolled computer was told to enrol again"; fi

# Pinned again by hand, beside another icon: remove takes out ours only.
echo '{"version":1,"bar":{"layout":{"left":[],"center":[],"right":[{"id":"omarchy.tray","pinned":["blueman","io.hopsense.hopsense"]}]}}}' > "$bar"
out=$("$HOME/.local/bin/hopsense-agent" autostart remove) || fail "autostart remove failed: $out"
grep -q '"pinned": *\[ *"blueman" *\]' "$bar" || fail "remove did not take out only our pin: $(cat "$bar")"
echo "$out" | grep -q "unpinned from Omarchy's bar" || fail "the unpin was not reported: $out"
[ ! -e "$unit" ] || fail "unit left behind"
[ ! -e "$entry" ] || fail "desktop entry left behind"
[ ! -e "$XDG_DATA_HOME/icons/hicolor/64x64/apps/hopsense.png" ] || fail "icon left behind"
grep -q -- '--user disable --now hopsense-agent.service' "$SYSTEMCTL_LOG" || fail "disable --now not requested on remove"
echo "install.sh: ok"

#!/bin/sh
# HopSense for Linux: a per-user install, no root.
#
#   tar xzf hopsense-<version>-linux-<arch>.tar.gz      (x86_64 or arm64)
#   cd hopsense-<version>-linux-<arch>
#   ./install.sh
#
# Copies the agent and the panel to ~/.local/bin (or $HOPSENSE_BIN_DIR),
# then asks the agent to register itself: a systemd user unit that starts
# with your graphical session, a launcher entry for the panel, and the
# icon. Everything lands under your own home directory; `hopsense-agent
# uninstall` takes it all out again. Nothing here needs sudo, and the
# script refuses to run as root so the files never end up in root's home.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
bin="${HOPSENSE_BIN_DIR:-$HOME/.local/bin}"

if [ "$(id -u)" -eq 0 ]; then
  echo "install.sh: run this as your own user, not as root; it installs under your home directory" >&2
  exit 2
fi
for f in hopsense-agent hopsense-panel; do
  [ -f "$here/$f" ] || { echo "install.sh: $f is not beside this script; unpack the whole archive" >&2; exit 2; }
done

# The panel is a WebKitGTK window; the agent needs nothing. Say which
# package to install rather than failing later with a linker's words. The
# one-line installer has already offered to install it.
if [ -z "${HOPSENSE_INSTALLER:-}" ] && [ -z "${HOPSENSE_SERVER:-}" ] && ! ldconfig -p 2>/dev/null | grep -q 'libwebkit2gtk-4\.1\.so'; then
  echo "note: WebKitGTK 4.1 is not installed, so the details window (hopsense-panel) will not open until it is."
  echo "      The agent and the tray do not need it. The package is:"
  echo "        Arch / Omarchy:   sudo pacman -S webkit2gtk-4.1"
  echo "        Debian / Ubuntu:  sudo apt install libwebkit2gtk-4.1-0"
  echo "        Fedora:           sudo dnf install webkit2gtk4.1"
fi

mkdir -p "$bin"
# A copy over a running executable fails with "Text file busy"; stop the
# service first when it is ours and running. The agent's queue is on disk,
# so the minute in flight is uploaded after the restart.
if command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet hopsense-agent.service 2>/dev/null; then
  echo "stopping the running agent"
  systemctl --user stop hopsense-agent.service
fi
install -m755 "$here/hopsense-agent" "$bin/hopsense-agent"
install -m755 "$here/hopsense-panel" "$bin/hopsense-panel"
echo "installed $bin/hopsense-agent and $bin/hopsense-panel"

# HOPSENSE_SERVER: a machine with no desktop, started at boot
# (2026-12-09). A server install stays one without it.
"$bin/hopsense-agent" autostart install ${HOPSENSE_SERVER:+--server}

case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo "note: $bin is not on your PATH; use the full path, or add it to your shell's PATH to type hopsense-agent directly" ;;
esac

# The one-line installer (web-install.sh) has already offered to connect
# this computer and says the rest itself.
[ -n "${HOPSENSE_INSTALLER:-}" ] && exit 0

# An upgrade keeps this computer's enrolment and history. Only a computer
# that is not enrolled is told to paste a setup link: printing the
# instructions after every upgrade told enrolled people to do something
# they must not (2026-09-13). `enrolled` reads the identity and writes
# nothing.
echo
if enrolment=$("$bin/hopsense-agent" enrolled 2>/dev/null); then
  echo "This computer is already $enrolment. Nothing else to do: it keeps its history and carries on measuring."
else
  echo "Next: this computer is not enrolled yet. Paste the setup link from your dashboard:"
  echo "  $bin/hopsense-agent enrol --link https://<your service>/e/XXXX-XXXX"
  echo "then check with"
  echo "  $bin/hopsense-agent status"
fi

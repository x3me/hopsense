#!/bin/sh
# HopSense on Linux or a Mac with one command, from the service that served
# this file. Re-run it to update. Nothing here needs root; the one thing it
# may offer to install with sudo, after a yes, is the library the details
# window needs on Linux.
#
#   curl -fsSL https://<service>/install.sh | sh                  asks, and recommends connecting
#   curl -fsSL https://<service>/install.sh | sh -s -- XXXX-XXXX  connects with this setup code
#   curl -fsSL https://<service>/install.sh | sh -s -- --yes      no questions, for scripts
#   ... | sh -s -- --yes --server XXXX-XXXX   a Linux machine with no desktop
#
# Everything runs from `main` on the last line, so a download cut short runs
# nothing at all.
set -u

usage() {
  cat <<EOF
Install $BRAND, or update it, from $SINK.

  sh install.sh [--yes] [--no-enrol] [--server] [SETUP-LINK-OR-CODE]

  SETUP-LINK-OR-CODE  connect this computer with it: a setup link
                      ($SINK/e/XXXX-XXXX) or the code alone
  --yes, -y           ask nothing: connect only with a link or code given here,
                      never run sudo
  --no-enrol          install without connecting this computer
  --server            Linux, a machine with no desktop: started at boot,
                      without the icon or the details window
  --help, -h          this text

Linux: into ~/.local/bin, started with your session. macOS: into
/Applications (or ~/Applications), started at login. No administrator rights.
EOF
}

# The service fills these in as it serves the file. From a checkout, the
# HOPSENSE_* variables stand in for them, which is how the tests run it.
SINK=${HOPSENSE_SINK:-'@@SINK@@'}
SLUG=${HOPSENSE_SLUG:-'@@SLUG@@'}
BRAND=${HOPSENSE_BRAND:-'@@BRAND@@'}
HOMES=${HOPSENSE_HOMES:-'@@HOMES@@'}

# The release key the updates are signed with, as a minisign public key. The
# agent carries the same key; a check made with either says the same.
RELEASE_KEY="RWQk/lJdiC2oN5yxLMGtJkZkcsUczkQBacSG1u40kG5o30qvXDn7AwXT"

# Apple Developer ID team identifier pinned when verifying macOS app bundles
# (confirmed against the published v0.1.82 disk image, 2026-12-05).
APPLE_TEAM_ID="T6G5MJ5ZD7"

say() { printf '%s\n' "$*"; }
step() { printf '  %s\n' "$*"; }
fail() {
  printf '%s install: %s\n' "$BRAND" "$*" >&2
  exit 1
}

# Questions are read from the terminal, not from stdin: under `curl | sh`
# stdin is this script. The terminal is opened once, on descriptor 3, so a
# file of answers (HOPSENSE_TTY, the tests) is read line after line rather
# than its first line every time. Opened, not tested with `[ -r ]`: in a
# container the node exists and the open still fails.
open_tty() {
  ASK=""
  [ -n "$YES" ] && return 0
  tty=${HOPSENSE_TTY:-/dev/tty}
  # Tried in a subshell first: a strict shell ends the whole script when an
  # `exec` redirection fails.
  if (exec 3<"$tty") 2>/dev/null; then
    exec 3<"$tty"
    ASK=1
  fi
  return 0
}

# ask <prompt>: the answer in $REPLY, empty when there is nobody to ask.
ask() {
  REPLY=""
  [ -n "$ASK" ] || return 0
  printf '%s ' "$1"
  IFS= read -r REPLY <&3 || REPLY=""
  # A pasted line may carry the terminal's carriage return.
  REPLY=$(printf '%s' "$REPLY" | tr -d '\r')
}

# agree <prompt>: a yes unless the answer starts with n. Nobody to ask is a
# no, so a script never gets sudo or a browser it did not ask for.
agree() {
  [ -n "$ASK" ] || return 1
  ask "$1"
  case "$REPLY" in [Nn]*) return 1 ;; *) return 0 ;; esac
}

fetch() {
  curl -fsSL --proto "$PROTO" "$1"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# The feeds are one line of JSON written by the sink, with no quote inside
# a value, so a pattern reads them without jq.
field() {
  printf '%s' "$1" | sed -n 's/.*"'"$2"'":"\([^"]*\)".*/\1/p'
}

detect() {
  case "$(uname -s)" in
    Linux)
      OS=linux
      # 64-bit ARM from 2026-10-18, Asahi on Apple silicon among them. A
      # service reads the feed's aarch64 as its arm64, as it does a Mac's.
      case "$(uname -m)" in
        x86_64 | amd64) ARCH=x86_64 ;;
        aarch64 | arm64) ARCH=aarch64 ;;
        *) fail "$BRAND for Linux is built for x86_64 and 64-bit ARM (aarch64), and this is $(uname -m)." ;;
      esac
      ;;
    Darwin)
      OS=darwin
      arch=$(uname -m)
      # A shell running under Rosetta reports x86_64 on Apple silicon.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
        arch=arm64
      fi
      # Apple silicon and, from 2026-10-08, Intel Macs, each its own build.
      case "$arch" in
        arm64) ARCH=aarch64 ;;
        x86_64) ARCH=x86_64 ;;
        *) fail "$BRAND for macOS is built for Apple silicon and Intel Macs, and this is $arch." ;;
      esac
      ;;
    *)
      fail "this installs on Linux or macOS. For Windows, download the installer: $SINK/download/windows"
      ;;
  esac
}

# The newest release this service offers: its version, a download address
# named after the file's own SHA-256, and the release signature.
read_feed() {
  feed=$(fetch "$SINK/updates/$SLUG/$OS/$ARCH/latest.json") \
    || fail "could not reach $SINK; check the connection and try again."
  VERSION=$(field "$feed" version)
  URL=$(field "$feed" url)
  SIGNATURE=$(field "$feed" signature)
  case "$VERSION" in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) fail "$SINK has no $BRAND release for this computer yet." ;;
  esac
  DIGEST=${URL##*/}
  case "$URL" in
    "$SINK/updates/assets/$DIGEST") ;;
    *) fail "the release address from $SINK is not one of its own; not installing." ;;
  esac
  [ ${#DIGEST} -eq 64 ] && [ -z "$(printf '%s' "$DIGEST" | tr -d '0-9a-f')" ] \
    || fail "the release address from $SINK carries no checksum; not installing."
}

download() {
  ARCHIVE="$TMP/release.tar.gz"
  step "Downloading $BRAND $VERSION..."
  fetch "$URL" >"$ARCHIVE" || fail "the download stopped; run the command again."
  [ "$(sha256 "$ARCHIVE")" = "$DIGEST" ] \
    || fail "the download does not match its checksum; not installing."
  printf '%s' "$SIGNATURE" >"$TMP/release.sig"
  step "Checksum verified."
}

b64_decode() {
  base64 -d "$1" 2>/dev/null || base64 -D -i "$1" 2>/dev/null
}

# Probe whether `openssl` supports both BLAKE2b-512 and raw Ed25519
# verification using RFC 8032 section 7.1 test vector 2 (1-byte message 0x72
# in a regular file: OpenSSL pkeyutl -rawin rejects /dev/null, and OpenSSL 3.x
# rejects 0-byte files with "Could not allocate 0 bytes"). Separating
# capability detection from signature rejection ensures LibreSSL or an old
# OpenSSL stops with the missing-verifier message rather than claiming the
# release was tampered with (2026-12-05).
openssl_can_verify_minisign() {
  command -v openssl >/dev/null 2>&1 || return 1
  p="$TMP/ossl-probe"
  rm -rf "$p"
  mkdir -p "$p" || return 1
  printf 'r' >"$p/msg"
  printf '%s' 'MCowBQYDK2VwAyEAPUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=' >"$p/pk.b64"
  printf '%s' 'kqAJqfDUyrhyDoILX2QlQKKye1QWUD+Ps3YiI+vbadoIWsHkPhWZbkWPNhPQ8R2MOHsurrQwKu6wDSkWErsMAA==' >"$p/sig.b64"
  ok=1
  if b64_decode "$p/pk.b64" >"$p/pk.der" \
    && b64_decode "$p/sig.b64" >"$p/sig.bin" \
    && openssl dgst -blake2b512 -binary "$p/msg" >"$p/h.bin" 2>/dev/null \
    && [ "$(wc -c <"$p/h.bin" | tr -d ' ')" -eq 64 ] \
    && openssl pkeyutl -verify -pubin -inkey "$p/pk.der" -keyform DER \
      -rawin -in "$p/msg" -sigfile "$p/sig.bin" >/dev/null 2>&1; then
    ok=0
  fi
  rm -rf "$p"
  return "$ok"
}

# Verify a minisign signature (outer base64 of the 4-line .minisig format)
# with openssl: supports both prehashed "ED" (BLAKE2b-512 of the archive) and
# legacy pure "Ed", verifies key-id match, and verifies the global signature
# over raw_signature || trusted_comment_body (2026-12-05).
verify_minisign_openssl() {
  archive=$1
  sig_file=$2
  v="$TMP/ossl-verify"
  rm -rf "$v"
  mkdir -p "$v" || return 1
  ok=1
  while :; do
    b64_decode "$sig_file" >"$v/minisig" || break
    line1=$(sed -n '1p' "$v/minisig" | tr -d '\r')
    line2=$(sed -n '2p' "$v/minisig" | tr -d '\r')
    line3=$(sed -n '3p' "$v/minisig" | tr -d '\r')
    line4=$(sed -n '4p' "$v/minisig" | tr -d '\r')
    line5=$(sed -n '5p' "$v/minisig" | tr -d '\r')
    case "$line1" in "untrusted comment: "*) ;; *) break ;; esac
    case "$line3" in "trusted comment: "*) ;; *) break ;; esac
    [ -n "$line2" ] && [ -n "$line4" ] && [ -z "$line5" ] || break

    # Public key layout: "Ed" (2 B) || key_id (8 B) || ed25519_pubkey (32 B).
    printf '%s' "$RELEASE_KEY" >"$v/pub.b64"
    b64_decode "$v/pub.b64" >"$v/pub.raw" || break
    [ "$(wc -c <"$v/pub.raw" | tr -d ' ')" -eq 42 ] || break
    printf 'Ed' >"$v/alg.pure"
    printf 'ED' >"$v/alg.prehash"
    dd if="$v/pub.raw" bs=1 count=2 of="$v/pub.alg" 2>/dev/null
    cmp -s "$v/pub.alg" "$v/alg.pure" || break
    dd if="$v/pub.raw" bs=1 skip=2 count=8 of="$v/pub.kid" 2>/dev/null
    # Fixed ASN.1 SubjectPublicKeyInfo header for Ed25519 (OID 1.3.101.112).
    printf '\060\052\060\005\006\003\053\145\160\003\041\000' >"$v/pub.der"
    dd if="$v/pub.raw" bs=1 skip=10 count=32 >>"$v/pub.der" 2>/dev/null

    # Signature layout: alg ("ED" or "Ed", 2 B) || key_id (8 B) || sig (64 B).
    printf '%s' "$line2" >"$v/sig.b64"
    b64_decode "$v/sig.b64" >"$v/sig.raw" || break
    [ "$(wc -c <"$v/sig.raw" | tr -d ' ')" -eq 74 ] || break
    dd if="$v/sig.raw" bs=1 count=2 of="$v/sig.alg" 2>/dev/null
    dd if="$v/sig.raw" bs=1 skip=2 count=8 of="$v/sig.kid" 2>/dev/null
    cmp -s "$v/pub.kid" "$v/sig.kid" || break
    dd if="$v/sig.raw" bs=1 skip=10 count=64 of="$v/sig.bin" 2>/dev/null

    printf '%s' "$line4" >"$v/gsig.b64"
    b64_decode "$v/gsig.b64" >"$v/gsig.bin" || break
    [ "$(wc -c <"$v/gsig.bin" | tr -d ' ')" -eq 64 ] || break

    if cmp -s "$v/sig.alg" "$v/alg.prehash"; then
      openssl dgst -blake2b512 -binary "$archive" >"$v/msg.bin" 2>/dev/null || break
      [ "$(wc -c <"$v/msg.bin" | tr -d ' ')" -eq 64 ] || break
      msg="$v/msg.bin"
    elif cmp -s "$v/sig.alg" "$v/alg.pure"; then
      msg="$archive"
    else
      break
    fi

    openssl pkeyutl -verify -pubin -inkey "$v/pub.der" -keyform DER \
      -rawin -in "$msg" -sigfile "$v/sig.bin" >/dev/null 2>&1 || break

    tcomment=${line3#"trusted comment: "}
    cat "$v/sig.bin" >"$v/gmsg.bin"
    printf '%s' "$tcomment" >>"$v/gmsg.bin"
    openssl pkeyutl -verify -pubin -inkey "$v/pub.der" -keyform DER \
      -rawin -in "$v/gmsg.bin" -sigfile "$v/gsig.bin" >/dev/null 2>&1 || break

    ok=0
    break
  done
  rm -rf "$v"
  return "$ok"
}

# Verify the release signature: first via an installed agent (which carries
# the key compiled in; "no release key" / unrecognized subcommand means it
# cannot check), else minisign when installed, else openssl when it supports
# BLAKE2b-512 and raw Ed25519. On Linux (second argument "required"), never
# install unverified: with neither minisign nor a usable openssl, refuse
# (decided 2026-12-05). On macOS, a rejection by any capable verifier also
# stops before unpacking, and when none is present (stock LibreSSL on a fresh
# install) install_macos still enforces team-pinned codesign + spctl.
check_signature() {
  if [ -n "${1:-}" ] && [ -x "$1" ]; then
    if out=$("$1" verify-update "$ARCHIVE" "$TMP/release.sig" 2>&1); then
      step "Signature verified."
      return 0
    fi
    case "$out" in
      *"no release key"* | *"unrecognized subcommand"* | *"unexpected argument"*) ;;
      *) fail "the release signature does not match; not installing." ;;
    esac
  fi
  if command -v minisign >/dev/null 2>&1; then
    b64_decode "$TMP/release.sig" >"$TMP/release.minisig" \
      || fail "the release signature is unreadable; not installing."
    minisign -Vqm "$ARCHIVE" -x "$TMP/release.minisig" -P "$RELEASE_KEY" >/dev/null 2>&1 \
      || fail "the release signature does not match; not installing."
    step "Signature verified."
    return 0
  fi
  if openssl_can_verify_minisign; then
    verify_minisign_openssl "$ARCHIVE" "$TMP/release.sig" \
      || fail "the release signature does not match; not installing."
    step "Signature verified."
    return 0
  fi
  if [ "${2:-}" = required ]; then
    fail "Cannot check the release signature: install minisign or openssl, then run this again."
  fi
}

# ---------------------------------------------------------------- connecting

# "to eu.hopsense.net as d_01…" from the agent's "enrolled as d_01… with
# https://eu.hopsense.net", or nothing when this computer is not enrolled.
enrolled() {
  line=$("$AGENT" enrolled 2>/dev/null) || return 1
  said=$(printf '%s' "$line" | sed -n 's/^enrolled as \(.*\) with [a-z]*:\/\/\(.*\)$/to \2 as \1/p')
  printf '%s' "${said:-($line)}"
}

try_enrol() {
  case "$1" in
    http://* | https://*) set -- --link "$1" ;;
    *) set -- --code "$1" --sink "$SINK" ;;
  esac
  if out=$("$AGENT" enrol "$@" 2>&1); then
    CONNECTED=$(enrolled) || CONNECTED=$(printf '%s' "$out" | head -n 1)
    step "Connected $CONNECTED."
    return 0
  fi
  step "$(printf '%s' "$out" | head -n 1)"
  return 1
}

open_browser() {
  if [ "$OS" = darwin ]; then
    open "$1" >/dev/null 2>&1 && return 0
  elif [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ] && command -v xdg-open >/dev/null 2>&1; then
    xdg-open "$1" >/dev/null 2>&1 &
    return 0
  fi
  return 1
}

# Connected is how HopSense is meant to be used, so it is recommended and
# the answer that needs no typing is yes; no is always on offer and costs
# nothing, because the computer then measures on its own and can be
# connected later (decided 2026-10-05).
connect() {
  if CONNECTED=$(enrolled); then
    step "This computer is already connected $CONNECTED."
    return 0
  fi
  CONNECTED=""
  [ -n "$NO_ENROL" ] && return 0
  if [ -n "$ENTRY" ]; then
    try_enrol "$ENTRY" && return 0
    [ -n "$ASK" ] || return 0
  fi
  [ -n "$ASK" ] || return 0
  say ""
  if [ "$HOMES" = 1 ]; then
    say "Connect this computer to your $BRAND home? Recommended: you see it from any"
    say "browser, beside the rest of your home's computers, and its history is kept"
    say "safe. Without it, $BRAND measures this computer on its own."
  else
    say "Connect this computer to ${SINK#*://}? Recommended: it is how your provider"
    say "sees your connection. Without it, $BRAND measures this computer on its own."
  fi
  agree "Connect it now? [Y/n]" || return 0
  if [ "$HOMES" = 1 ]; then
    say "Paste this computer's setup link. No link yet? Press Enter and your home opens"
    say "in the browser: sign in with your email, choose Add a home device, then"
    say "Create setup link, and copy it."
  else
    say "Paste the setup link or code your provider gave you."
  fi
  opened=""
  tries=0
  while :; do
    ask "Setup link:"
    if [ -z "$REPLY" ]; then
      if [ "$HOMES" = 1 ] && [ -z "$opened" ]; then
        opened=1
        if open_browser "$SINK/"; then
          say "Opened $SINK in your browser. Paste the link here when you have it."
        else
          say "Open $SINK in a browser, then paste the link here."
        fi
        continue
      fi
      return 0
    fi
    try_enrol "$REPLY" && return 0
    tries=$((tries + 1))
    [ "$tries" -lt 3 ] || return 0
    say "Check the link and paste it again, or press Enter to skip."
  done
}

# -------------------------------------------------------------------- Linux

# The details window is a WebKitGTK window; the agent and the tray work
# without it. The package names are the distributions' own.
webkit() {
  if { ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null; } | grep -q 'libwebkit2gtk-4\.1\.so'; then
    return 0
  fi
  if command -v pacman >/dev/null 2>&1; then
    cmd="pacman -S --needed --noconfirm webkit2gtk-4.1"
  elif command -v apt-get >/dev/null 2>&1; then
    cmd="apt-get install -y libwebkit2gtk-4.1-0"
  elif command -v dnf >/dev/null 2>&1; then
    cmd="dnf install -y webkit2gtk4.1"
  elif command -v zypper >/dev/null 2>&1; then
    cmd="zypper --non-interactive install libwebkit2gtk-4_1-0"
  else
    step "The details window needs WebKitGTK 4.1; install it with your package manager."
    return 0
  fi
  say ""
  say "The details window needs WebKitGTK 4.1, which this computer does not have."
  if agree "Install it now with sudo $cmd? [Y/n]" && sudo $cmd; then
    step "WebKitGTK installed."
  else
    step "Later, for the details window: sudo $cmd"
  fi
}

install_linux() {
  BIN=${HOPSENSE_BIN_DIR:-$HOME/.local/bin}
  installed=""
  if [ -x "$BIN/hopsense-agent" ]; then
    installed=$("$BIN/hopsense-agent" --version 2>/dev/null | cut -d' ' -f2)
  fi
  if [ "$installed" = "$VERSION" ]; then
    step "$BRAND $VERSION is already installed."
    AGENT="$BIN/hopsense-agent"
    connect
    [ -n "$SERVER" ] || webkit
    # Started again in case it was stopped: install is idempotent, and a
    # server install stays one whether or not --server is given.
    "$AGENT" autostart install ${SERVER:+--server} >/dev/null 2>&1 || true
  else
    download
    check_signature "${installed:+$BIN/hopsense-agent}" required
    mkdir "$TMP/unpacked" || fail "could not unpack in $TMP."
    tar -xzf "$ARCHIVE" -C "$TMP/unpacked" || fail "the download is not a $BRAND release; not installing."
    # Guard empty find before dirname: `dirname ""` prints `.`, which would
    # otherwise execute ./install.sh from the caller's working directory
    # (2026-12-05).
    installer=$(find "$TMP/unpacked" -name install.sh -type f | head -n 1)
    [ -n "$installer" ] || fail "the download holds no installer; not installing."
    dir=$(dirname "$installer")
    [ -x "$dir/hopsense-agent" ] || fail "the download holds no agent; not installing."
    # Connected before it starts, so the first minute it measures is
    # already the home's.
    AGENT="$dir/hopsense-agent"
    connect
    [ -n "$SERVER" ] || webkit
    out=$(HOPSENSE_BIN_DIR="$BIN" HOPSENSE_INSTALLER=web HOPSENSE_SERVER="$SERVER" sh "$dir/install.sh" 2>&1) \
      || fail "the install did not finish: $out"
    printf '%s\n' "$out" | sed 's/^/  /'
    AGENT="$BIN/hopsense-agent"
  fi
  case ":$PATH:" in
    *":$BIN:"*) RUN=hopsense-agent ;;
    *) RUN="$BIN/hopsense-agent" ;;
  esac
  say ""
  if [ -n "$SERVER" ]; then
    say "$BRAND $VERSION is installed as a server: it starts at boot. To see it: $RUN autostart status"
  elif command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet hopsense-agent.service 2>/dev/null; then
    say "$BRAND $VERSION is running: its icon is in your bar, and hopsense-panel opens the details."
  else
    say "$BRAND $VERSION is installed. Start it with: $RUN run"
  fi
  finish
}

# -------------------------------------------------------------------- macOS

install_macos() {
  ID="io.hopsense.$SLUG"
  APPS=${HOPSENSE_APPS_DIR:-/Applications}
  # An administrator may write /Applications on a stock Mac; anyone else
  # gets their own Applications folder.
  if [ ! -d "$APPS" ] || [ ! -w "$APPS" ]; then
    APPS="$HOME/Applications"
  fi
  APP="$APPS/$BRAND.app"
  installed=""
  # A folder named in HOPSENSE_APPS_DIR is the only place looked in, so a
  # packager's or a test's install never meets the copy the person uses.
  if [ -n "${HOPSENSE_APPS_DIR:-}" ]; then
    set -- "$APP"
  else
    set -- "$APP" "/Applications/$BRAND.app" "$HOME/Applications/$BRAND.app"
  fi
  for candidate in "$@"; do
    if [ -d "$candidate" ] && [ "$(defaults read "$candidate/Contents/Info" CFBundleIdentifier 2>/dev/null)" = "$ID" ]; then
      APP=$candidate
      installed=$(defaults read "$APP/Contents/Info" CFBundleShortVersionString 2>/dev/null)
      break
    fi
  done
  running=""
  if [ -n "$installed" ] && pgrep -f "$APP/Contents/MacOS/hopsense-agent" >/dev/null 2>&1; then
    running=1
  fi
  if [ "$installed" = "$VERSION" ]; then
    step "$BRAND $VERSION is already installed."
  elif [ -n "$running" ]; then
    # A running agent is replaced by its own updater, which stops launchd's
    # job, waits for it to let go, swaps the app and starts it again; this
    # script does not race it.
    step "$BRAND $installed is running and updates itself. To update now, choose"
    step "Check for updates in its menu."
  else
    download
    # When an installed agent (or minisign) is available, verify the release
    # signature before unpacking the archive (2026-12-05).
    check_signature "${installed:+$APP/Contents/MacOS/hopsense-agent}"
    mkdir "$TMP/unpacked" || fail "could not unpack in $TMP."
    tar -xzf "$ARCHIVE" -C "$TMP/unpacked" || fail "the download is not a $BRAND release; not installing."
    new="$TMP/unpacked/$BRAND.app"
    [ "$(defaults read "$new/Contents/Info" CFBundleIdentifier 2>/dev/null)" = "$ID" ] \
      || fail "the download holds no $BRAND app; not installing."
    # Signed by our Apple team and notarized by Apple, checked here because
    # curl leaves no quarantine flag and so Gatekeeper never looks (2026-12-05).
    codesign --verify --deep --strict \
      -R="anchor apple generic and certificate leaf[subject.OU] = \"$APPLE_TEAM_ID\"" \
      "$new" >/dev/null 2>&1 \
      && spctl --assess --type execute "$new" >/dev/null 2>&1 \
      || fail "the app is not signed and notarized as it should be; not installing."
    step "Signature and notarization verified."
    mkdir -p "$APPS" || fail "could not create $APPS."
    target="$APPS/$BRAND.app"
    backup_dir=""
    backup=""
    # Move any existing bundle aside before placing the new one so a failed
    # move restores the old installation instead of deleting it (2026-12-05).
    if [ -e "$target" ] || [ -L "$target" ]; then
      backup_dir=$(mktemp -d "$APPS/.$SLUG.old.XXXXXX") || fail "could not prepare swap in $APPS."
      backup="$backup_dir/$BRAND.app"
      if ! mv "$target" "$backup"; then
        rmdir "$backup_dir" 2>/dev/null || true
        fail "could not move existing $BRAND aside."
      fi
    fi
    if ! mv "$new" "$target"; then
      if [ -n "$backup" ] && { [ -e "$backup" ] || [ -L "$backup" ]; }; then
        mv "$backup" "$target" >/dev/null 2>&1 || true
      fi
      if [ -n "$backup_dir" ]; then
        rmdir "$backup_dir" 2>/dev/null || true
      fi
      fail "could not put $BRAND in $APPS."
    fi
    if [ -n "$backup_dir" ]; then
      rm -rf "$backup_dir"
    fi
    if [ -n "$installed" ] && [ "$APP" != "$target" ] && { [ -e "$APP" ] || [ -L "$APP" ]; }; then
      rm -rf "$APP"
    fi
    APP="$target"
  fi
  AGENT="$APP/Contents/MacOS/hopsense-agent"
  RUN="\"$AGENT\""
  connect
  say ""
  if [ -n "$running" ]; then
    say "$BRAND is running: its icon is in the menu bar."
  elif [ -n "${HOPSENSE_NO_START:-}" ]; then
    say "$BRAND $VERSION is in $APPS."
  else
    # Opened through LaunchServices, never run from here: macOS then asks
    # its local-network question for the app itself, not for this terminal
    # (design/blocked-and-no-network.md). Connected, it opens as it does
    # for a person, with its details on screen; not connected, it says
    # `run` and stays in the menu bar, because this terminal has just
    # asked for the link.
    if [ -n "$CONNECTED" ]; then
      open "$APP" || fail "could not open $APP."
    else
      open "$APP" --args run || fail "could not open $APP."
    fi
    say "$BRAND $VERSION is starting: its icon appears in the menu bar."
  fi
  finish
}

# A connected agent takes new versions from its service by itself; one on
# its own has no service to take them from, so the command is the update.
finish() {
  if [ -z "$CONNECTED" ]; then
    say "Not connected yet. To connect it later: $RUN enrol --link <setup link>"
    say "To update, run the same command again; once connected, it updates itself."
  else
    say "New versions install themselves."
  fi
  if "$AGENT" uninstall --help >/dev/null 2>&1; then
    say "To remove it: $RUN uninstall"
  elif [ "$OS" = linux ]; then
    say "To remove it: $RUN autostart remove && rm $BIN/hopsense-agent $BIN/hopsense-panel"
  fi
}

main() {
  YES=""
  NO_ENROL=""
  SERVER=""
  ENTRY=""
  for arg in "$@"; do
    case "$arg" in
      -y | --yes) YES=1 ;;
      --server) SERVER=1 ;;
      --no-enrol | --no-enroll) NO_ENROL=1 ;;
      -h | --help)
        usage
        exit 0
        ;;
      -*) fail "unknown option $arg (see --help)" ;;
      *) ENTRY=$arg ;;
    esac
  done
  case "$SINK$SLUG$BRAND$HOMES" in
    *@@*) fail "fetch this script from a service: curl -fsSL https://<service>/install.sh | sh" ;;
  esac
  case "$SINK" in
    https://*) PROTO='=https' ;;
    http://*) PROTO='=http,https' ;;
    file://*) PROTO='=file' ;;
    *) fail "$SINK is not an address this script can fetch from." ;;
  esac
  if [ "$(id -u)" -eq 0 ]; then
    fail "run it as yourself, without sudo: $BRAND installs under your own home folder."
  fi
  [ -n "${HOME:-}" ] || fail "HOME is not set."
  command -v curl >/dev/null 2>&1 || fail "curl is needed."
  detect
  if [ -n "$SERVER" ] && [ "$OS" != linux ]; then
    fail "--server is for Linux."
  fi
  open_tty
  TMP=$(mktemp -d) || fail "could not make a temporary folder."
  trap 'rm -rf "$TMP"' EXIT
  trap 'exit 130' INT TERM
  say "$BRAND installer: ${SINK#*://}"
  read_feed
  CONNECTED=""
  if [ "$OS" = linux ]; then
    install_linux
  else
    install_macos
  fi
}

main "$@"

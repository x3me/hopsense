#!/bin/sh
# Exercise web-install.sh's macOS branch offline (runs on both macOS and Linux
# using fake uname, defaults, codesign, spctl, pgrep, tar, mv, and open).
#
#   sh probe/agent/packaging/test-web-install-macos.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $1" >&2; exit 1; }

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

real_tar=$(command -v tar)
real_mv=$(command -v mv)
real_openssl=$(command -v openssl 2>/dev/null || true)
mkdir -p "$tmp/fakebin" "$tmp/sink/updates/assets" "$tmp/sink/updates/hopsense/darwin/aarch64"

# Simulate stock macOS LibreSSL (no blake2b512 / Ed25519 rawin) unless a case
# asks for the host's real openssl, so codesign/swap cases exercise the stock
# Mac path on both macOS (even with Homebrew OpenSSL) and Linux CI.
cat > "$tmp/fakebin/openssl" <<FAKE
#!/bin/sh
if [ "\${USE_REAL_OPENSSL:-0}" = 1 ] && [ -n "$real_openssl" ]; then
  exec "$real_openssl" "\$@"
fi
exit 1
FAKE

cat > "$tmp/fakebin/uname" <<'FAKE'
#!/bin/sh
case "${1:-}" in
  -s) echo Darwin ;;
  -m) echo arm64 ;;
  *) echo Darwin ;;
esac
FAKE

cat > "$tmp/fakebin/defaults" <<'FAKE'
#!/bin/sh
# defaults read <bundle>/Contents/Info <key>
plist="$2"
key="$3"
[ -f "$plist" ] || exit 1
sed -n "s/^${key}=//p" "$plist"
FAKE

cat > "$tmp/fakebin/codesign" <<'FAKE'
#!/bin/sh
printf 'codesign' >> "$TEST_LOG"
for a in "$@"; do
  printf ' |%s|' "$a" >> "$TEST_LOG"
done
printf '\n' >> "$TEST_LOG"
exit "${FAKE_CODESIGN_EXIT:-0}"
FAKE

cat > "$tmp/fakebin/spctl" <<'FAKE'
#!/bin/sh
echo "spctl $*" >> "$TEST_LOG"
exit 0
FAKE

cat > "$tmp/fakebin/pgrep" <<'FAKE'
#!/bin/sh
exit 1
FAKE

cat > "$tmp/fakebin/open" <<'FAKE'
#!/bin/sh
echo "open $*" >> "$TEST_LOG"
exit 0
FAKE

cat > "$tmp/fakebin/tar" <<FAKE
#!/bin/sh
echo "tar \$*" >> "\$TEST_LOG"
exec "$real_tar" "\$@"
FAKE

cat > "$tmp/fakebin/mv" <<FAKE
#!/bin/sh
echo "mv \$*" >> "\$TEST_LOG"
if [ "\${FAKE_FAIL_INSTALL_MV:-0}" = 1 ]; then
  case "\$1" in
    */unpacked/*) exit 1 ;;
  esac
fi
exec "$real_mv" "\$@"
FAKE

chmod +x "$tmp/fakebin/"*
export PATH="$tmp/fakebin:$PATH"

# Build a synthetic macOS release tarball (version 0.2.0).
make_bundle() {
  dest="$1" ver="$2" marker="$3" verify_mode="$4"
  mkdir -p "$dest/Contents/MacOS"
  printf 'CFBundleIdentifier=io.hopsense.hopsense\nCFBundleShortVersionString=%s\n' "$ver" \
    > "$dest/Contents/Info"
  touch "$dest/Contents/$marker"
  cat > "$dest/Contents/MacOS/hopsense-agent" <<AGENT
#!/bin/sh
case "\${1:-}" in
  verify-update)
    echo "verify-update \$*" >> "\$TEST_LOG"
    case "$verify_mode" in
      ok) exit 0 ;;
      bad) echo "signature invalid" >&2; exit 1 ;;
      unsupported) echo "error: unrecognized subcommand 'verify-update'" >&2; exit 2 ;;
    esac
    ;;
  enrolled) exit 1 ;;
  uninstall) exit 0 ;;
esac
exit 0
AGENT
  chmod +x "$dest/Contents/MacOS/hopsense-agent"
}

make_bundle "$tmp/stage/HopSense.app" "0.2.0" "NEW_MARKER" "ok"
"$real_tar" -czf "$tmp/release.tar.gz" -C "$tmp/stage" "HopSense.app"
digest=$(sha256_file "$tmp/release.tar.gz")
cp "$tmp/release.tar.gz" "$tmp/sink/updates/assets/$digest"
sink="file://$tmp/sink"
printf '{"version":"0.2.0","url":"%s/updates/assets/%s","signature":"c2lnbmF0dXJl"}' \
  "$sink" "$digest" > "$tmp/sink/updates/hopsense/darwin/aarch64/latest.json"

run_mac() {
  HOPSENSE_SINK="$sink" HOPSENSE_SLUG=hopsense HOPSENSE_BRAND=HopSense \
    HOPSENSE_HOMES=1 HOPSENSE_NO_START=1 HOPSENSE_APPS_DIR="$APPS" \
    HOPSENSE_TTY="$tmp/no-tty" sh "${WEB_INSTALL_SCRIPT:-$here/web-install.sh}" --yes --no-enrol 2>&1
}

# 1. codesign pins our Apple Developer ID team (T6G5MJ5ZD7).
APPS="$tmp/apps-pin"
mkdir -p "$APPS"
export TEST_LOG="$tmp/pin.log"
: > "$TEST_LOG"
out=$(run_mac) || fail "fresh macOS install failed: $out"
want_req='|-R=anchor apple generic and certificate leaf[subject.OU] = "T6G5MJ5ZD7"|'
grep -Fq -- "$want_req" "$TEST_LOG" \
  || fail "codesign missing Apple team pin: $(cat "$TEST_LOG")"
[ -f "$APPS/HopSense.app/Contents/NEW_MARKER" ] || fail "new bundle not installed"

# Wrong team fails codesign and installs nothing.
APPS="$tmp/apps-badteam"
mkdir -p "$APPS"
: > "$TEST_LOG"
if out=$(FAKE_CODESIGN_EXIT=3 run_mac); then
  fail "wrong-team bundle was installed: $out"
fi
[ ! -e "$APPS/HopSense.app" ] || fail "wrong-team bundle left behind"

# 2. Installed agent checks the release signature BEFORE tar -xzf.
APPS="$tmp/apps-badsig"
mkdir -p "$APPS"
make_bundle "$APPS/HopSense.app" "0.1.0" "OLD_MARKER" "bad"
export TEST_LOG="$tmp/badsig.log"
: > "$TEST_LOG"
if out=$(run_mac); then
  fail "bad release signature was accepted on macOS update: $out"
fi
echo "$out" | grep -Fq "the release signature does not match; not installing." \
  || fail "unexpected refusal message: $out"
grep -q '^verify-update ' "$TEST_LOG" || fail "installed agent did not run verify-update"
if grep -q '^tar ' "$TEST_LOG"; then
  fail "tar unpacked archive before/after failed signature check: $(cat "$TEST_LOG")"
fi
[ -f "$APPS/HopSense.app/Contents/OLD_MARKER" ] || fail "old bundle disturbed on bad signature"

# 3. Failed swap restores the previously installed bundle instead of deleting it.
APPS="$tmp/apps-rollback"
mkdir -p "$APPS"
make_bundle "$APPS/HopSense.app" "0.1.0" "OLD_MARKER" "unsupported"
export TEST_LOG="$tmp/rollback.log"
: > "$TEST_LOG"
if out=$(FAKE_FAIL_INSTALL_MV=1 run_mac); then
  fail "install unexpectedly succeeded when mv failed: $out"
fi
[ -f "$APPS/HopSense.app/Contents/OLD_MARKER" ] \
  || fail "old bundle was lost when swap failed (not restored)"
if find "$APPS" -maxdepth 1 -name '.hopsense.old.*' | grep -q .; then
  fail "backup directory left behind after rollback"
fi

# 4. Successful upgrade replaces the old bundle and cleans up its backup directory.
: > "$TEST_LOG"
out=$(run_mac) || fail "upgrade failed: $out"
[ -f "$APPS/HopSense.app/Contents/NEW_MARKER" ] || fail "new bundle missing after upgrade"
[ ! -e "$APPS/HopSense.app/Contents/OLD_MARKER" ] || fail "old marker lingered after upgrade"
if find "$APPS" -maxdepth 1 -name '.hopsense.old.*' | grep -q .; then
  fail "backup directory left behind after successful upgrade"
fi

# 5. When a capable openssl is present on macOS, a bad release signature stops
# before tar -xzf even on a fresh install with no installed agent.
if [ -n "$real_openssl" ] && "$real_openssl" dgst -blake2b512 -binary /dev/null >/dev/null 2>&1; then
  APPS="$tmp/apps-ossl-badsig"
  mkdir -p "$APPS"
  export TEST_LOG="$tmp/ossl-badsig.log"
  : > "$TEST_LOG"
  if out=$(USE_REAL_OPENSSL=1 run_mac); then
    fail "capable openssl on macOS accepted bad signature: $out"
  fi
  echo "$out" | grep -Fq "the release signature does not match; not installing." \
    || fail "unexpected refusal with real openssl: $out"
  if grep -q '^tar ' "$TEST_LOG"; then
    fail "tar ran despite openssl rejecting signature: $(cat "$TEST_LOG")"
  fi

  # 5b. A valid prehashed minisign signature verifies cleanly with openssl on
  # macOS (including case-insensitive APFS) and installs the bundle.
  "$real_openssl" genpkey -algorithm ED25519 -out "$tmp/t.key" 2>/dev/null
  "$real_openssl" pkey -in "$tmp/t.key" -pubout -outform DER -out "$tmp/t.pub.der" 2>/dev/null
  printf '\001\002\003\004\005\006\007\010' >"$tmp/t.kid"
  printf 'Ed' >"$tmp/t.pub.raw"
  cat "$tmp/t.kid" >>"$tmp/t.pub.raw"
  dd if="$tmp/t.pub.der" bs=1 skip=12 count=32 >>"$tmp/t.pub.raw" 2>/dev/null
  t_pub=$(base64 <"$tmp/t.pub.raw" | tr -d '\r\n')
  sed "s|^RELEASE_KEY=.*|RELEASE_KEY=\"$t_pub\"|" "$here/web-install.sh" >"$tmp/web-install-testkey.sh"
  "$real_openssl" dgst -blake2b512 -binary "$tmp/release.tar.gz" >"$tmp/t.msg"
  "$real_openssl" pkeyutl -sign -inkey "$tmp/t.key" -rawin -in "$tmp/t.msg" -out "$tmp/t.sig"
  printf 'ED' >"$tmp/t.sig.raw"
  cat "$tmp/t.kid" "$tmp/t.sig" >>"$tmp/t.sig.raw"
  l2=$(base64 <"$tmp/t.sig.raw" | tr -d '\r\n')
  tc="timestamp:1700000000	file:release.tar.gz"
  cat "$tmp/t.sig" >"$tmp/t.gmsg"
  printf '%s' "$tc" >>"$tmp/t.gmsg"
  "$real_openssl" pkeyutl -sign -inkey "$tmp/t.key" -rawin -in "$tmp/t.gmsg" -out "$tmp/t.gsig"
  l4=$(base64 <"$tmp/t.gsig" | tr -d '\r\n')
  good_sig=$(printf 'untrusted comment: test\n%s\ntrusted comment: %s\n%s\n' "$l2" "$tc" "$l4" | base64 | tr -d '\r\n')
  printf '{"version":"0.2.0","url":"%s/updates/assets/%s","signature":"%s"}' \
    "$sink" "$digest" "$good_sig" > "$tmp/sink/updates/hopsense/darwin/aarch64/latest.json"
  APPS="$tmp/apps-ossl-goodsig"
  mkdir -p "$APPS"
  export TEST_LOG="$tmp/ossl-goodsig.log"
  : > "$TEST_LOG"
  out=$(USE_REAL_OPENSSL=1 WEB_INSTALL_SCRIPT="$tmp/web-install-testkey.sh" run_mac) \
    || fail "capable openssl on macOS rejected valid signature: $out"
  echo "$out" | grep -Fq "Signature verified." || fail "missing Signature verified. on macOS: $out"
  [ -f "$APPS/HopSense.app/Contents/NEW_MARKER" ] || fail "valid-sig macOS bundle not installed"
fi

echo "test-web-install-macos.sh: ok"

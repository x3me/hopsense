#!/bin/sh
# Exercise web-install.sh the way CI can, with nothing outside this machine:
# a service laid out as files (`file://`, the same paths a sink serves), a
# release built from the real agent, a fresh HOME per case, and fakes for
# what must not happen for real: `systemctl`, `sudo`, the package manager,
# `ldconfig` (so the details window's library is always missing) and the
# service's enrolment (a code `GOOD-CODE` enrols, anything else is refused).
# The answers a person would type come from a file (HOPSENSE_TTY).
#
#   sh probe/agent/packaging/test-web-install.sh probe/target/debug/hopsense-agent
set -eu
agent=${1:?path to a built hopsense-agent}
agent=$(cd "$(dirname "$agent")" && pwd)/$(basename "$agent")
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $1" >&2; exit 1; }

version=$("$agent" --version | cut -d' ' -f2)
sink="file://$tmp/sink"
mkdir -p "$tmp/fakebin" "$tmp/sink/updates/assets"

# The fakes. Every call is recorded; nothing is installed or started.
cat > "$tmp/fakebin/systemctl" <<'FAKE'
#!/bin/sh
echo "$*" >> "$TEST_LOG"
case "$*" in
  *is-active*) exit 0 ;;
  *is-enabled*) echo enabled ;;
esac
exit 0
FAKE
cat > "$tmp/fakebin/sudo" <<'FAKE'
#!/bin/sh
echo "sudo $*" >> "$TEST_LOG"
exit 0
FAKE
# Omarchy's shell, as `omarchy-shell` reaches it (agent/src/omarchy.rs): the
# bar's config in $HOME/.omarchy-shell.json, a tray with nothing pinned until
# a set. A list sent bare is refused, since `qs` takes one apart. Without
# this, a run on an Omarchy laptop would pin on its real bar.
cat > "$tmp/fakebin/omarchy-shell" <<'FAKE'
#!/bin/sh
echo "omarchy-shell $*" >> "$TEST_LOG"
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
# Linger, which a server install asks for: off until it is set, and never
# the real one of whoever runs this test.
cat > "$tmp/fakebin/loginctl" <<'FAKE'
#!/bin/sh
echo "loginctl $*" >> "$TEST_LOG"
case "$1" in show-user) echo no ;; esac
exit 0
FAKE
printf '#!/bin/sh\nexit 0\n' > "$tmp/fakebin/pacman"
printf '#!/bin/sh\nexit 0\n' > "$tmp/fakebin/ldconfig"
# The machine as a case says it (FAKE_MACHINE), this one's otherwise.
real_uname=$(command -v uname)
cat > "$tmp/fakebin/uname" <<FAKE
#!/bin/sh
if [ "\${1:-}" = -m ] && [ -n "\${FAKE_MACHINE:-}" ]; then echo "\$FAKE_MACHINE"; exit 0; fi
exec $real_uname "\$@"
FAKE
chmod +x "$tmp/fakebin/"*
export PATH="$tmp/fakebin:$PATH"

# Build a self-contained throwaway Ed25519 minisign key pair with openssl so
# every case exercises real signature verification without committing a private
# key (2026-12-05).
b64_line() {
  base64 <"$1" | tr -d '\r\n'
}

flip_byte_at() {
  src=$1 dst=$2 off=$3
  orig=$(dd if="$src" bs=1 skip="$off" count=1 2>/dev/null | od -An -tu1 | tr -d ' \n')
  flipped=$(( (orig + 1) % 256 ))
  oct=$(printf '%03o' "$flipped")
  if [ "$off" -gt 0 ]; then
    dd if="$src" bs=1 count="$off" of="$dst" 2>/dev/null
  else
    : >"$dst"
  fi
  printf "\\$oct" >>"$dst"
  tail -c "+$((off + 2))" "$src" >>"$dst"
}

openssl genpkey -algorithm ED25519 -out "$tmp/test.key" 2>/dev/null
openssl pkey -in "$tmp/test.key" -pubout -outform DER -out "$tmp/test.pub.der" 2>/dev/null
printf '\001\002\003\004\005\006\007\010' >"$tmp/test.kid"
printf 'Ed' >"$tmp/test.pub.raw"
cat "$tmp/test.kid" >>"$tmp/test.pub.raw"
dd if="$tmp/test.pub.der" bs=1 skip=12 count=32 >>"$tmp/test.pub.raw" 2>/dev/null
test_pubkey=$(b64_line "$tmp/test.pub.raw")
sed "s|^RELEASE_KEY=.*|RELEASE_KEY=\"$test_pubkey\"|" "$here/web-install.sh" >"$tmp/web-install-testkey.sh"
if cmp -s "$here/web-install.sh" "$tmp/web-install-testkey.sh"; then
  fail "could not substitute RELEASE_KEY into test copy of web-install.sh"
fi

# sign_minisig <file> [ED|Ed] [trusted-comment-body] -> writes outer base64 to stdout.
sign_minisig() {
  file=$1
  alg=${2:-ED}
  tcomment=${3:-"timestamp:1700000000	file:release.tar.gz"}
  sd=$(mktemp -d "$tmp/sign.XXXXXX")
  if [ "$alg" = ED ]; then
    openssl dgst -blake2b512 -binary "$file" >"$sd/msg"
    openssl pkeyutl -sign -inkey "$tmp/test.key" -rawin -in "$sd/msg" -out "$sd/sig.bin"
  else
    openssl pkeyutl -sign -inkey "$tmp/test.key" -rawin -in "$file" -out "$sd/sig.bin"
  fi
  printf '%s' "$alg" >"$sd/sig.raw"
  cat "$tmp/test.kid" "$sd/sig.bin" >>"$sd/sig.raw"
  line2=$(b64_line "$sd/sig.raw")
  cat "$sd/sig.bin" >"$sd/gmsg"
  printf '%s' "$tcomment" >>"$sd/gmsg"
  openssl pkeyutl -sign -inkey "$tmp/test.key" -rawin -in "$sd/gmsg" -out "$sd/gsig.bin"
  line4=$(b64_line "$sd/gsig.bin")
  printf 'untrusted comment: test minisign signature\n%s\ntrusted comment: %s\n%s\n' \
    "$line2" "$tcomment" "$line4" >"$sd/minisig"
  b64_line "$sd/minisig"
  rm -rf "$sd"
}

write_feed() {
  ver=$1 file=$2 sig=$3
  digest=$(sha256sum "$file" | cut -d' ' -f1)
  cp "$file" "$tmp/sink/updates/assets/$digest"
  mkdir -p "$tmp/sink/updates/hopsense/linux/x86_64"
  printf '{"version":"%s","url":"%s/updates/assets/%s","signature":"%s"}' \
    "$ver" "$sink" "$digest" "$sig" > "$tmp/sink/updates/hopsense/linux/x86_64/latest.json"
}

# The release. Its agent is the real one, except that `enrol` is answered
# here the way a service would: GOOD-CODE enrols, by writing the identity
# the real agent then reads; anything else is refused.
release() {
  rel="$tmp/build/hopsense-$1-linux-x86_64"
  rm -rf "$tmp/build"
  mkdir -p "$rel"
  cat > "$rel/hopsense-agent" <<WRAP
#!/bin/sh
if [ "\${1:-}" = enrol ]; then
  echo "enrol \$*" >> "\$TEST_LOG"
  case "\$*" in
    *GOOD-CODE*)
      state=\$("$agent" status | sed -n 's/.*"state_dir": "\\(.*\\)".*/\\1/p')
      sed -i 's|"device_id": null|"device_id": "d_WEB"|; s|"sink_url": null|"sink_url": "https://home.example"|' "\$state/identity.json"
      echo "enrolled as d_WEB with home"
      exit 0 ;;
  esac
  echo "enrolment failed: the code is not known" >&2
  exit 1
fi
exec "$agent" "\$@"
WRAP
  printf '#!/bin/sh\nexit 0\n' > "$rel/hopsense-panel"
  chmod +x "$rel/hopsense-agent" "$rel/hopsense-panel"
  cp "$here/linux/install.sh" "$rel/install.sh"
  tar -czf "$tmp/release.tar.gz" -C "$tmp/build" "hopsense-$1-linux-x86_64"
  sig=$(sign_minisig "$tmp/release.tar.gz" "${2:-ED}")
  write_feed "$1" "$tmp/release.tar.gz" "$sig"
}

# One person's computer: a HOME of its own, its XDG folders inside it.
computer() {
  export HOME="$tmp/$1"
  export XDG_CONFIG_HOME="$HOME/.config"
  export XDG_DATA_HOME="$HOME/.local/share"
  export XDG_STATE_HOME="$HOME/.local/state"
  export TEST_LOG="$tmp/$1.log"
  mkdir -p "$HOME"
  : > "$TEST_LOG"
}

# run <homes> <answers file or "none"> [arguments]
run() {
  homes=$1 answers=$2
  shift 2
  tty=$answers
  [ "$answers" = none ] && tty="$tmp/no-terminal"
  HOPSENSE_SINK="$sink" HOPSENSE_SLUG=hopsense HOPSENSE_BRAND=HopSense \
    HOPSENSE_HOMES="$homes" HOPSENSE_TTY="$tty" WAYLAND_DISPLAY= DISPLAY= \
    sh "${WEB_INSTALL_SCRIPT:-$tmp/web-install-testkey.sh}" "$@" 2>&1
}

unset HOPSENSE_BIN_DIR
release "$version"

# 1. A fresh install from a setup page: the code on the command line, no
# terminal. Connected before it starts; never sudo without a person.
computer fresh
out=$(run 0 none GOOD-CODE) || fail "fresh install failed: $out"
echo "$out"
[ -x "$HOME/.local/bin/hopsense-agent" ] || fail "agent not installed"
[ -x "$HOME/.local/bin/hopsense-panel" ] || fail "panel not installed"
grep -q -- "enrol enrol --code GOOD-CODE --sink $sink" "$TEST_LOG" || fail "the code was not enrolled with this service: $(cat "$TEST_LOG")"
grep -q -- '--user enable --now hopsense-agent.service' "$TEST_LOG" || fail "the agent was not started"
echo "$out" | grep -q 'Checksum verified.' || fail "the checksum was not reported"
echo "$out" | grep -q 'Signature verified.' || fail "the release signature was not verified"
echo "$out" | grep -q 'Connected to home.example as d_WEB.' || fail "the connection was not reported"
echo "$out" | grep -q 'Later, for the details window: sudo pacman -S --needed --noconfirm webkit2gtk-4.1' \
  || fail "the WebKitGTK command was not given"
if grep -q '^sudo' "$TEST_LOG"; then fail "sudo ran with nobody to ask"; fi
if echo "$out" | grep -q 'not enrolled yet'; then fail "install.sh's own next step printed"; fi
echo "$out" | grep -q "is running" || fail "it did not say it is running"
echo "$out" | grep -q 'New versions install themselves.' || fail "a connected computer was not told it updates itself"
echo "$out" | grep -q 'To remove it:' || fail "the remove line is missing"
grep -q '"pinned": *\[ *"io.hopsense.hopsense" *\]' "$HOME/.omarchy-shell.json" \
  || fail "the icon was not pinned to Omarchy's bar: $(cat "$HOME/.omarchy-shell.json")"
echo "$out" | grep -q "pinned HopSense to Omarchy's bar" || fail "the pin was not reported"

# 2. The same command again: nothing to download, still connected, started.
# The person unpinned the icon in between, and it stays unpinned.
: > "$TEST_LOG"
echo '{"version":1,"bar":{"layout":{"left":[],"center":[],"right":[{"id":"omarchy.tray","pinned":[]}]}}}' > "$HOME/.omarchy-shell.json"
out=$(run 0 none) || fail "re-run failed: $out"
if grep -q 'setBarWidget' "$TEST_LOG"; then fail "the re-run pinned the icon again"; fi
echo "$out" | grep -q "HopSense $version is already installed." || fail "the re-run downloaded again: $out"
echo "$out" | grep -q 'already connected to home.example as d_WEB.' || fail "the re-run did not see the connection: $out"
if grep -q '^enrol' "$TEST_LOG"; then fail "an enrolled computer was enrolled again"; fi
grep -q -- '--user enable --now hopsense-agent.service' "$TEST_LOG" || fail "the re-run did not start it"

# 3. An update: a newer release, checked by the installed agent first. A
# development build carries no release key and so cannot check (it goes
# ahead); a release build carries one and must refuse this test's made-up
# signature.
release 99.0.0
if "$agent" verify-update /dev/null /dev/null 2>&1 | grep -q 'no release key'; then
  out=$(run 0 none) || fail "update failed: $out"
  echo "$out" | grep -q 'Downloading HopSense 99.0.0' || fail "the update was not downloaded: $out"
else
  if out=$(run 0 none); then fail "an update with a bad signature installed: $out"; fi
  echo "$out" | grep -q 'the release signature does not match; not installing.' || fail "the refusal did not say why: $out"
fi
release "$version"

# 4. A person, a household service, no link yet: the recommendation, yes by
# pressing Enter, a wrong code, the right one, then yes to WebKitGTK.
computer guided
printf '\nWRONG-CODE\nGOOD-CODE\ny\n' > "$tmp/answers"
out=$(run 1 "$tmp/answers") || fail "guided install failed: $out"
echo "$out"
echo "$out" | grep -q 'Connect this computer to your HopSense home? Recommended' || fail "enrolment was not recommended"
echo "$out" | grep -q 'enrolment failed: the code is not known' || fail "the refusal was not shown"
echo "$out" | grep -q 'Check the link and paste it again' || fail "it did not ask again"
[ "$(grep -c '^enrol' "$TEST_LOG")" -eq 2 ] || fail "expected two enrolment attempts: $(cat "$TEST_LOG")"
echo "$out" | grep -q 'Connected to home.example as d_WEB.' || fail "the second code did not connect"
grep -q '^sudo pacman -S --needed --noconfirm webkit2gtk-4.1' "$TEST_LOG" || fail "WebKitGTK was not installed after a yes"

# 5. A person who says no to both: measured on its own, told how to connect.
computer declined
printf 'n\nn\n' > "$tmp/answers"
out=$(run 1 "$tmp/answers") || fail "declined install failed: $out"
if grep -q '^enrol\|^sudo' "$TEST_LOG"; then fail "a no was not respected: $(cat "$TEST_LOG")"; fi
echo "$out" | grep -q 'Not connected yet. To connect it later:' || fail "no way to connect later was given"
echo "$out" | grep -q 'To update, run the same command again' || fail "a computer on its own was not told how to update"
[ -x "$HOME/.local/bin/hopsense-agent" ] || fail "a no to connecting stopped the install"

# 6. No link yet and no browser to open: where to get one, then a skip.
computer nolink
printf 'y\n\n\nn\n' > "$tmp/answers"
out=$(run 1 "$tmp/answers") || fail "no-link install failed: $out"
echo "$out" | grep -q "Open $sink in a browser, then paste the link here." || fail "where to get a link was not said: $out"
echo "$out" | grep -q 'Not connected yet.' || fail "the skip was not reported"

# 7. A provider's service: a code from the provider, not a home.
computer provider
printf 'y\nGOOD-CODE\nn\n' > "$tmp/answers"
out=$(run 0 "$tmp/answers") || fail "provider install failed: $out"
echo "$out" | grep -q 'Paste the setup link or code your provider gave you.' || fail "the provider's words were not used"
echo "$out" | grep -q 'Connected to home.example as d_WEB.' || fail "the provider's code did not connect"

# 8. A download that is not what the service named: refused, nothing changed.
computer tampered
digest=$(sed -n 's/.*assets\/\([0-9a-f]*\)".*/\1/p' "$tmp/sink/updates/hopsense/linux/x86_64/latest.json")
cp "$tmp/sink/updates/assets/$digest" "$tmp/good"
printf 'x' >> "$tmp/sink/updates/assets/$digest"
if out=$(run 0 none); then fail "a tampered download installed: $out"; fi
echo "$out" | grep -q 'does not match its checksum; not installing.' || fail "the refusal did not say why: $out"
[ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "a tampered download left an agent"
cp "$tmp/good" "$tmp/sink/updates/assets/$digest"

# 9. The file itself, not fetched from a service: it says so and stops.
computer unserved
if out=$(HOPSENSE_TTY="$tmp/no-terminal" sh "$here/web-install.sh" 2>&1); then fail "an unserved script ran: $out"; fi
echo "$out" | grep -q 'fetch this script from a service' || fail "an unserved script did not say what to do: $out"

# 10. A 64-bit ARM computer (2026-10-18): the same install, from the feed
# named by the machine's own word for itself. Only that feed is there, so
# an install proves it was the one asked.
computer arm
mv "$tmp/sink/updates/hopsense/linux/x86_64" "$tmp/sink/updates/hopsense/linux/aarch64"
export FAKE_MACHINE=aarch64
out=$(run 0 none GOOD-CODE) || fail "an arm64 install failed: $out"
[ -x "$HOME/.local/bin/hopsense-agent" ] || fail "agent not installed on arm64"
echo "$out" | grep -q 'Connected to home.example as d_WEB.' || fail "the arm64 install did not connect: $out"

# 11. A computer there is no build for: refused by name, nothing installed.
computer riscv
export FAKE_MACHINE=riscv64
if out=$(run 0 none GOOD-CODE); then fail "an install on riscv64 went ahead: $out"; fi
echo "$out" | grep -q 'built for x86_64 and 64-bit ARM (aarch64), and this is riscv64.' \
  || fail "the refusal did not name the builds: $out"
[ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "a refused computer has an agent"
unset FAKE_MACHINE
mv "$tmp/sink/updates/hopsense/linux/aarch64" "$tmp/sink/updates/hopsense/linux/x86_64"

# 12. Pure un-prehashed Ed25519 ("Ed") minisign signature verifies too.
release "$version" Ed
computer pure_ed
out=$(run 0 none --no-enrol) || fail "pure Ed25519 signature failed: $out"
echo "$out" | grep -q 'Signature verified.' || fail "pure Ed25519 did not report verified"
[ -x "$HOME/.local/bin/hopsense-agent" ] || fail "pure Ed25519 did not install"

# 14. A machine with no desktop (2026-12-09): started at
# boot, without the tray, linger asked for, nothing for a desktop, no
# WebKitGTK; and a plain re-run, as an update is, keeps it a server.
release "$version"
computer server
out=$(run 0 none --yes --server GOOD-CODE) || fail "server install failed: $out"
unit="$XDG_CONFIG_HOME/systemd/user/hopsense-agent.service"
grep -q ' run --headless$' "$unit" || fail "the server unit does not run headless: $(cat "$unit")"
grep -q '^WantedBy=default.target$' "$unit" || fail "the server unit does not start at boot: $(cat "$unit")"
grep -q '^loginctl enable-linger ' "$TEST_LOG" || fail "linger was not asked for: $(cat "$TEST_LOG")"
grep -q -- '--user reenable hopsense-agent.service' "$TEST_LOG" || fail "the server unit was not enabled"
[ ! -e "$XDG_DATA_HOME/applications/hopsense.desktop" ] || fail "a server got a launcher entry"
if grep -q 'setBarWidget' "$TEST_LOG"; then fail "a server pinned an icon"; fi
if echo "$out" | grep -q 'WebKitGTK'; then fail "a server was offered WebKitGTK: $out"; fi
echo "$out" | grep -q 'installed as a server: it starts at boot' || fail "it did not say it is a server: $out"
echo "$out" | grep -q 'Connected to home.example as d_WEB.' || fail "the server did not connect: $out"
: > "$TEST_LOG"
out=$(run 0 none --yes) || fail "server re-run failed: $out"
grep -q ' run --headless$' "$unit" || fail "a plain re-run made the server a desktop install: $(cat "$unit")"
[ ! -e "$XDG_DATA_HOME/applications/hopsense.desktop" ] || fail "a plain re-run gave the server a launcher entry"

# 13. All 7 signature tamper / wrong-key cases (using openssl without minisign).
# Build a PATH without minisign if the host happens to have it installed.
noms_dir="$tmp/nomsbin"
mkdir -p "$noms_dir"
for tool in sh curl uname mktemp rm cp mv sed tr cut head tail sha256sum id mkdir tar gzip dirname find base64 dd cmp wc cat grep chmod od openssl systemctl sudo omarchy-shell pacman ldconfig loginctl; do
  if p=$(command -v "$tool" 2>/dev/null); then
    ln -sf "$p" "$noms_dir/$tool"
  fi
done

release "$version" ED
good_sig=$(sign_minisig "$tmp/release.tar.gz" ED)
printf '%s' "$good_sig" | base64 -d >"$tmp/good.minisig"
l1=$(sed -n '1p' "$tmp/good.minisig")
l2=$(sed -n '2p' "$tmp/good.minisig")
l3=$(sed -n '3p' "$tmp/good.minisig")
l4=$(sed -n '4p' "$tmp/good.minisig")

expect_sig_refused() {
  label=$1
  computer "tamper_$label"
  if out=$(PATH="$noms_dir" run 0 none --no-enrol); then
    fail "case $label installed despite invalid signature: $out"
  fi
  echo "$out" | grep -Fq 'the release signature does not match; not installing.' \
    || fail "case $label gave wrong refusal: $out"
  [ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "case $label left an agent"
}

# 13a. Appended byte (checksum updated in feed so only signature catches it).
cp "$tmp/release.tar.gz" "$tmp/appended.tar.gz"
printf 'x' >>"$tmp/appended.tar.gz"
write_feed "$version" "$tmp/appended.tar.gz" "$good_sig"
expect_sig_refused appended_archive

# 13b. Mid-file bit flip (checksum updated in feed).
flip_byte_at "$tmp/release.tar.gz" "$tmp/flipped.tar.gz" 16
write_feed "$version" "$tmp/flipped.tar.gz" "$good_sig"
expect_sig_refused flipped_archive

# 13c. Tampered primary signature (line 2 last byte flipped).
printf '%s' "$l2" | base64 -d >"$tmp/l2.raw"
flip_byte_at "$tmp/l2.raw" "$tmp/l2.bad" 73
bad_l2=$(b64_line "$tmp/l2.bad")
bad_sig=$(printf '%s\n%s\n%s\n%s\n' "$l1" "$bad_l2" "$l3" "$l4" | base64 | tr -d '\r\n')
write_feed "$version" "$tmp/release.tar.gz" "$bad_sig"
expect_sig_refused primary_sig

# 13d. Tampered trusted comment (global signature must reject).
bad_sig=$(printf '%s\n%s\n%s forged\n%s\n' "$l1" "$l2" "$l3" "$l4" | base64 | tr -d '\r\n')
write_feed "$version" "$tmp/release.tar.gz" "$bad_sig"
expect_sig_refused trusted_comment

# 13e. Tampered global signature (line 4 last byte flipped).
printf '%s' "$l4" | base64 -d >"$tmp/l4.raw"
flip_byte_at "$tmp/l4.raw" "$tmp/l4.bad" 63
bad_l4=$(b64_line "$tmp/l4.bad")
bad_sig=$(printf '%s\n%s\n%s\n%s\n' "$l1" "$l2" "$l3" "$bad_l4" | base64 | tr -d '\r\n')
write_feed "$version" "$tmp/release.tar.gz" "$bad_sig"
expect_sig_refused global_sig

# 13f. Wrong key ID in signature header (line 2 byte 3 flipped).
flip_byte_at "$tmp/l2.raw" "$tmp/l2.kid" 3
bad_kid=$(b64_line "$tmp/l2.kid")
bad_sig=$(printf '%s\n%s\n%s\n%s\n' "$l1" "$bad_kid" "$l3" "$l4" | base64 | tr -d '\r\n')
write_feed "$version" "$tmp/release.tar.gz" "$bad_sig"
expect_sig_refused wrong_key_id

# 13g. Wrong public key (real web-install.sh's pinned key vs throwaway signature).
write_feed "$version" "$tmp/release.tar.gz" "$good_sig"
WEB_INSTALL_SCRIPT="$here/web-install.sh" expect_sig_refused wrong_pubkey

# 14. Neither minisign nor a usable openssl: refuse with the exact message.
want_noverify="Cannot check the release signature: install minisign or openssl, then run this again."

# 14a. No openssl and no minisign on PATH.
noverify_dir="$tmp/noverifybin"
mkdir -p "$noverify_dir"
cp -P "$noms_dir/"* "$noverify_dir/"
rm -f "$noverify_dir/openssl"
computer no_verifier
if out=$(PATH="$noverify_dir" run 0 none --no-enrol); then
  fail "installed with neither minisign nor openssl: $out"
fi
echo "$out" | grep -Fq "$want_noverify" || fail "missing-verifier message mismatch: $out"
[ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "missing-verifier run left an agent"

# 14b. Incapable openssl (cannot do blake2b512 / Ed25519 rawin): same refusal, not "tampered".
oldossl_dir="$tmp/oldosslbin"
mkdir -p "$oldossl_dir"
cp -P "$noverify_dir/"* "$oldossl_dir/"
printf '#!/bin/sh\nexit 1\n' >"$oldossl_dir/openssl"
chmod +x "$oldossl_dir/openssl"
computer old_openssl
if out=$(PATH="$oldossl_dir" run 0 none --no-enrol); then
  fail "installed with incapable openssl: $out"
fi
echo "$out" | grep -Fq "$want_noverify" || fail "incapable-openssl message mismatch: $out"
[ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "incapable-openssl run left an agent"

# 15. An archive without install.sh must fail and never execute ./install.sh in CWD.
mkdir -p "$tmp/empty-pkg" "$tmp/decoy-cwd"
printf 'nothing here\n' >"$tmp/empty-pkg/README"
tar -czf "$tmp/empty.tar.gz" -C "$tmp/empty-pkg" README
empty_sig=$(sign_minisig "$tmp/empty.tar.gz" ED)
write_feed "$version" "$tmp/empty.tar.gz" "$empty_sig"
printf '#!/bin/sh\ntouch "%s/decoy-ran"\nexit 0\n' "$tmp" >"$tmp/decoy-cwd/install.sh"
printf '#!/bin/sh\nexit 0\n' >"$tmp/decoy-cwd/hopsense-agent"
chmod +x "$tmp/decoy-cwd/install.sh" "$tmp/decoy-cwd/hopsense-agent"
computer no_installer
if out=$(cd "$tmp/decoy-cwd" && run 0 none --no-enrol); then
  fail "archive without install.sh succeeded: $out"
fi
echo "$out" | grep -Fq 'the download holds no installer; not installing.' \
  || fail "empty-archive refusal mismatch: $out"
[ ! -e "$tmp/decoy-ran" ] || fail "decoy ./install.sh in CWD was executed"
[ ! -e "$HOME/.local/bin/hopsense-agent" ] || fail "empty-archive run left an agent"

sh "$here/test-web-install-macos.sh"

echo "web-install.sh: ok"

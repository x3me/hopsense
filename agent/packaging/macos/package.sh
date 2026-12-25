#!/bin/bash
# Build HopSense.app and HopSense-<version>.dmg from an already-built
# release binary. macOS only: it needs iconutil, hdiutil and (to sign)
# codesign and notarytool.
#
#   agent/packaging/macos/package.sh [--stage STAGE] [--name BRAND]
#                                    [--arch arm64|x86_64|universal]
#                                    [--target-dir DIR] [--out DIR]
#                                    [--panel PATH | --no-panel]
#                                    [--updater PATH | --no-updater]
#
# The bundle carries three executables in Contents/MacOS: the updater, agent, and the
# panel the tray's "Show details" opens. The
# panel is its own Cargo workspace on purpose — it drags Tauri and a
# webview toolkit in, which have no business in the agent's build — so a
# plain `cargo build --release` at probe/ does NOT build it and this script
# does not either. Build it first:
#
#   cargo build --release --manifest-path panel/Cargo.toml
#
# and it is found at panel/target/release/hopsense-panel. It is brand
# neutral: one build goes into every branded bundle, and the agent tells it
# its name and state directory when it starts it. Missing is an error
# rather than a smaller DMG, because a bundle with no panel silently drops
# a menu item and nobody notices for a week; `--no-panel` says so out loud
# for the rare agent-only image.
#
# Architectures (2026-10-08). `--arch` says
# which Mac the bundle is for, at `assemble`, and every later stage reads it
# from the record: arm64 (Apple silicon, the default) from target/release,
# x86_64 (Intel) from the `x86_64-apple-darwin` target directories, each
# binary checked to be that architecture. The Intel files carry `-x86_64` in
# their names (HopSense-<version>-x86_64.dmg); Apple silicon's keep the
# names they always had. Assembling the Intel bundle runs its binaries, so
# on Apple silicon it needs Rosetta.
#
# One disk image for every Mac (2026-10-09): `--arch universal` takes its
# binaries from the `universal-apple-darwin` target directories, where the
# release puts each program's two builds joined by `lipo -create`, and
# checks that each holds both. Its disk image is
# HopSense-<version>-universal.dmg, the one a person downloads, and it makes
# no update archive: updates stay per chip, so only the first download
# carries both.
#
# Stages. With no --stage (or `--stage all`) this does everything below in
# order, which is what a developer and ci.yml run. The release workflow runs
# the stages separately, in different jobs, so that no signing credential is
# ever in an environment that compiles, installs or runs fetched code:
#
#   assemble     the .app from the built binaries: runs them (brand pack,
#                version, Info.plist, icons, updater readiness). Needs NO
#                credential and must never be given one.
#   sign         Developer ID signature over every executable and the bundle,
#                then the DMG and its signature (ad-hoc without an identity).
#                Runs only Apple's tools on files; the keychain it creates is
#                deleted when the stage ends.
#   notarize     notarytool, then staple the DMG (and the app, when an update
#                archive will be made). Apple's tools only.
#   archive      the update archive: the stapled app as a ustar tarball.
#   sign-update  the Tauri signature over that archive. Runs only the pinned
#                signer ($TAURI_CLI); portable, no macOS tool needed.
#   verify       checks the signature with the public key compiled into the
#                helper the bundle ships, writes signing.txt, reports.
#
# Every stage after `assemble` needs --name (HopSense, or a white-label brand) and reads
# what earlier stages recorded in <out>/<name>.package, a key=value file it
# parses and never sources.
#
# Signing and notarization are opt-in by environment, never by flag, and
# every variable is read only when it is NON-EMPTY. An absent repository
# secret arrives as an empty string, and tools treat "present but empty"
# as "a certificate was provided" and then fail on a zero-byte file — the
# failure omacal hit on its first run. With nothing set this builds an
# unsigned DMG and says so.
#
#   APPLE_CERTIFICATE            base64 of the Developer ID Application .p12   (sign)
#   APPLE_CERTIFICATE_PASSWORD   the .p12's export password                     (sign)
#   APPLE_SIGNING_IDENTITY       "Developer ID Application: <name> (<team>)"   (sign)
#   APPLE_API_ISSUER             App Store Connect issuer UUID                 (notarize)
#   APPLE_API_KEY                its key id                                    (notarize)
#   APPLE_API_KEY_PATH           the .p8 file, or                              (notarize)
#   APPLE_API_KEY_CONTENT        its contents, written to a private temporary
#                                file for the stage and removed after it
#   TAURI_SIGNING_PRIVATE_KEY    the update signing key                        (sign-update)
#   TAURI_SIGNING_PRIVATE_KEY_PASSWORD                                         (sign-update)
#
# macOS updates are user initiated. The helper is a separate workspace,
# keeping the agent and measurement panel independent of its HTTP client.
# HOPSENSE_REQUIRE_UPDATER=1 makes a release fail unless signing,
# notarization and the updater key are all configured; each stage refuses
# as soon as its own part is missing. Developer builds without keys remain
# notify-only.
set -euo pipefail

cd "$(dirname "$0")/../../.."      # probe/
stage=all
name=
arch=arm64
target_dir=""
out_dir="target/macos"
panel=""
want_panel=yes
updater=""
want_updater=yes
while [ $# -gt 0 ]; do
  case "$1" in
    --stage) stage="$2"; shift 2 ;;
    --name) name="$2"; shift 2 ;;
    --arch) arch="$2"; shift 2 ;;
    --target-dir) target_dir="$2"; shift 2 ;;
    --out) out_dir="$2"; shift 2 ;;
    --panel) panel="$2"; shift 2 ;;
    --no-panel) want_panel=no; shift ;;
    --updater) updater="$2"; shift 2 ;;
    --no-updater) want_updater=no; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$stage" in
  all|assemble|sign|notarize|archive|sign-update|verify) ;;
  *) echo "unknown stage: $stage" >&2; exit 2 ;;
esac
case "$arch" in
  arm64) triple="" ;;
  x86_64) triple="x86_64-apple-darwin/" ;;
  universal) triple="universal-apple-darwin/" ;;
  *) echo "unknown architecture: $arch (arm64, x86_64 or universal)" >&2; exit 2 ;;
esac
# Where each binary is built for this architecture, unless named.
[ -n "$target_dir" ] || target_dir="target/${triple}release"
[ -n "$panel" ] || panel="panel/target/${triple}release/hopsense-panel"
[ -n "$updater" ] || updater="updater/target/${triple}release/hopsense-updater"

require_updater() { [ "${HOPSENSE_REQUIRE_UPDATER:-0}" = 1 ]; }

# --- The record one stage leaves for the next -------------------------------
#
# Stages run in different jobs in the release, on files handed over between
# them, so what an earlier stage learned travels in a file. It is parsed
# field by field against the values each field may take. Sourcing it would
# let whatever wrote it run code in the stage that holds a key.

check_name() {
  case "$1" in
    ''|*[!A-Za-z0-9]*) echo "not a brand name: '$1'" >&2; exit 2 ;;
  esac
}

state_file() { echo "$out_dir/$name.package"; }

state_get() {
  local key=$1 value
  value=$(sed -n "s/^$key=//p" "$(state_file)" | tail -1)
  case "$key=$value" in
    version=[0-9]*.[0-9]*.[0-9]*) case "$value" in *[!0-9.]*) ;; *) echo "$value"; return ;; esac ;;
    panel=yes|panel=no|updater=yes|updater=no|update_key=yes|update_key=no) echo "$value"; return ;;
    arch=arm64|arch=x86_64|arch=universal) echo "$value"; return ;;
    # A record from before architectures were named is Apple silicon's.
    arch=) echo arm64; return ;;
    signed=yes|signed=ad-hoc|signed=no|notarized=yes|notarized=no|archive=yes|archive=no) echo "$value"; return ;;
    signed=|notarized=|archive=) echo no; return ;;
  esac
  echo "$(state_file): bad or missing $key ('$value')" >&2
  exit 2
}

# A file's name without its extension: Apple silicon's as it always was,
# Intel's and the universal one's with their architecture, so all three can
# sit side by side in a release.
stem() {
  case "$arch" in
    x86_64|universal) echo "$name-$version-$arch" ;;
    *) echo "$name-$version" ;;
  esac
}

# What `lipo -archs` should say of every binary in this bundle, in the
# order it is compared in (sorted).
expected_archs() {
  if [ "$arch" = universal ]; then echo "arm64 x86_64"; else echo "$arch"; fi
}

state_set() {
  local file tmp
  file=$(state_file); tmp="$file.tmp"
  { grep -v "^$1=" "$file" 2>/dev/null || true; printf '%s=%s\n' "$1" "$2"; } > "$tmp"
  mv "$tmp" "$file"
}

# Everything a stage after `assemble` needs to know, from the record.
load() {
  check_name "$name"
  [ -f "$(state_file)" ] || { echo "no $(state_file): run --stage assemble first" >&2; exit 2; }
  version=$(state_get version)
  arch=$(state_get arch)
  app="$out_dir/$name.app"
  dmg="$out_dir/$(stem).dmg"
  archive="$out_dir/$(stem).app.tar.gz"
  [ -d "$app" ] || { echo "no bundle at $app" >&2; exit 2; }
  # Every field once, here, where a bad one stops the stage; later reads
  # sit inside conditions, where a failed substitution would only read as
  # "no".
  for field in panel updater update_key signed notarized archive; do
    state_get "$field" >/dev/null
  done
}

# --- 1. Assemble ------------------------------------------------------------

stage_assemble() {
  local binary="$target_dir/hopsense-agent"
  if [ "$want_updater" = yes ] && [ ! -x "$updater" ]; then
    echo "no updater at $updater; cargo build --release --manifest-path updater/Cargo.toml, or pass --no-updater" >&2
    exit 2
  fi
  [ -x "$binary" ] || { echo "no binary at $binary; cargo build --release first" >&2; exit 2; }
  if [ "$want_panel" = yes ] && [ ! -x "$panel" ]; then
    echo "no panel at $panel." >&2
    echo "The panel is its own workspace, so the agent's release build does not" >&2
    echo "produce it. Build it with" >&2
    echo "  cargo build --release --manifest-path panel/Cargo.toml" >&2
    echo "or pass --no-panel to build an agent-only bundle on purpose." >&2
    exit 2
  fi

  # Every binary is the architecture this bundle is for: an Apple silicon
  # binary in an Intel bundle installs and never runs. Asked before any of
  # them is run, so a mismatch says so instead of failing to execute. lipo
  # is Apple's; on Linux, where this script's shape is checked, there is
  # nothing to ask.
  if command -v lipo >/dev/null 2>&1; then
    local exe got
    for exe in "$binary" "$updater" "$panel"; do
      [ -x "$exe" ] || continue
      got=$(lipo -archs "$exe" | tr ' ' '\n' | sort | xargs)
      [ "$got" = "$(expected_archs)" ] || { echo "$exe is $got, not $(expected_archs)" >&2; exit 2; }
    done
  fi

  # Assembling runs the binaries. An Intel bundle on Apple silicon runs
  # them through Rosetta, and without it the shell says only "Bad CPU type".
  if [ "$arch" = x86_64 ] && [ "$(uname -m)" = arm64 ] && ! arch -x86_64 /usr/bin/true 2>/dev/null; then
    echo "assembling the Intel bundle runs its binaries, and this Mac has no Rosetta:" >&2
    echo "  softwareupdate --install-rosetta --agree-to-license" >&2
    exit 2
  fi

  # The brand pack the binary was built with decides every name here, so the
  # app cannot describe a different build than it ships.
  # JSON, one field per line: the brand pack as the binary carries it.
  local brand_name version
  brand_name=$("$binary" brand | sed -n 's/^  "name": "\(.*\)",$/\1/p')
  version=$("$binary" --version | sed -n 's/^.* \([0-9][0-9.]*\) (protocol.*$/\1/p')
  [ -n "$brand_name" ] && [ -n "$version" ] || { echo "cannot read the brand pack from $binary" >&2; exit 2; }
  check_name "$brand_name"
  if [ -n "$name" ] && [ "$name" != "$brand_name" ]; then
    echo "--name $name, but $binary is built as $brand_name" >&2; exit 2
  fi
  name=$brand_name
  if [ "$want_updater" = yes ] && [ "$("$updater" --version)" != "$version" ]; then
    echo "updater version differs from the agent" >&2; exit 2
  fi

  local app="$out_dir/$name.app"
  rm -rf "$app" "$out_dir/$(stem).dmg" "$out_dir/$(stem).app.tar.gz" \
    "$out_dir/$(stem).app.tar.gz.sig" "$out_dir/dmg" "$out_dir/$name.iconset"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

  # The panel goes in Contents/MacOS beside the agent, which is exactly where
  # `agent/src/tray/panel.rs` looks: next to `current_exe`, never on PATH.
  # Inside the bundle it also inherits this Info.plist — the same identity,
  # the same LSUIElement, so opening the window puts no icon in the Dock.
  cp "$binary" "$app/Contents/MacOS/hopsense-agent"
  if [ "$want_updater" = yes ]; then
    cp "$updater" "$app/Contents/MacOS/hopsense-updater"
  fi
  if [ "$want_panel" = yes ]; then
    cp "$panel" "$app/Contents/MacOS/hopsense-panel"
  else
    echo "building WITHOUT the panel: the tray will not offer \"Show details\""
  fi
  "$binary" bundle --info-plist > "$app/Contents/Info.plist"
  "$binary" bundle --iconset "$out_dir/$name.iconset" >/dev/null
  iconutil -c icns "$out_dir/$name.iconset" -o "$app/Contents/Resources/icon.icns"
  rm -rf "$out_dir/$name.iconset"
  # The licences travel with the copy: HopSense's own two, and the notices
  # of the third-party software it is built from, which every one of those
  # licences asks for (tools/gen-third-party.py writes that file). A bundle
  # without them is not assembled.
  local notice
  for notice in LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.txt; do
    [ -f "$notice" ] || { echo "no $notice in probe/; the bundle carries it" >&2; exit 2; }
    cp "$notice" "$app/Contents/Resources/$notice"
  done
  # A bundle with no CFBundleExecutable to run is a bundle that does nothing,
  # and a plist macOS cannot parse is the same. Fail here rather than in
  # Finder, using Apple's own parser where it exists (it always does on a
  # Mac; this script is also run on Linux to check its shape).
  local plistbuddy=/usr/libexec/PlistBuddy exe_name
  if [ -x "$plistbuddy" ]; then
    "$plistbuddy" -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist" >/dev/null
    exe_name=$("$plistbuddy" -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")
    [ -x "$app/Contents/MacOS/$exe_name" ] || {
      echo "CFBundleExecutable names $exe_name, which is not in Contents/MacOS" >&2; exit 2; }
  else
    echo "no PlistBuddy here: skipping the plist parse check"
  fi

  # Whether the helper carries a usable verification key is a question for
  # the helper, and asking it means running it, so it is asked here, in the
  # one stage that holds nothing worth stealing.
  local update_key=no
  if [ "$want_updater" = yes ] && "$updater" --ready; then
    update_key=yes
  fi
  printf 'version=%s\narch=%s\npanel=%s\nupdater=%s\nupdate_key=%s\n' \
    "$version" "$arch" "$want_panel" "$want_updater" "$update_key" > "$(state_file)"
}

# --- 2. Sign ----------------------------------------------------------------

# Every executable in the bundle, ad-hoc signed. A function rather than a
# loop inside an `if`, so a failure is this function's exit status and not
# an `exit` out of the whole script.
# The bundle's executables in the order they can be signed: every helper
# first, then the one Info.plist names, because codesign takes signing the
# bundle's main executable as signing the bundle, and that refuses a helper
# with no signature (2026-10-08: "code object is not signed at all, in
# subcomponent hopsense-updater"). An Apple silicon binary always carries
# the linker's ad-hoc signature, so this never showed until the Intel
# bundle, whose binaries come out of the linker unsigned.
executables_in_order() {
  local main exe
  main=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")
  for exe in "$app/Contents/MacOS/"*; do
    [ "$(basename "$exe")" = "$main" ] || echo "$exe"
  done
  echo "$app/Contents/MacOS/$main"
}

adhoc_sign_executables() {
  local exe
  while IFS= read -r exe; do
    codesign --force --sign - "$exe" || return 1
  done < <(executables_in_order)
}

stage_sign() {
  load
  # What arrives here was built somewhere else. A bundle is directories and
  # regular files; a link could point the image or the archive at a file
  # outside it, such as the certificate this stage writes for a moment.
  local odd
  odd=$(find "$app" ! -type f ! -type d -print -quit)
  [ -z "$odd" ] || { echo "$app carries something that is not a file or a directory: $odd" >&2; exit 2; }
  rm -rf "$dmg" "$out_dir/dmg"

  local signed=no
  if [ -n "${APPLE_CERTIFICATE:-}" ] && [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
    # Not `local`: the trap below runs after this function has returned,
    # when a local would already be gone.
    work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hopsense-signing.XXXXXX")
    keychain="$work/signing.keychain-db"
    # The stage runs in its own subshell, so this fires when signing is
    # done: the identity is not left unlocked for whatever runs next.
    trap 'security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT
    local keychain_password
    keychain_password=$(uuidgen)
    # A fresh directory per call: the release signs three bundles in one
    # job (Apple silicon, Intel, universal), and a fixed keychain name once
    # died on "A keychain with the same name already exists" after the
    # first was signed and notarized.
    security create-keychain -p "$keychain_password" "$keychain"
    security set-keychain-settings -lut 21600 "$keychain"
    security unlock-keychain -p "$keychain_password" "$keychain"
    (umask 077; printf '%s' "$APPLE_CERTIFICATE" | base64 --decode > "$work/certificate.p12")
    security import "$work/certificate.p12" -k "$keychain" \
      -P "${APPLE_CERTIFICATE_PASSWORD:-}" -T /usr/bin/codesign
    rm -f "$work/certificate.p12"
    security set-key-partition-list -S apple-tool:,apple:,codesign: \
      -s -k "$keychain_password" "$keychain" >/dev/null
    security list-keychain -d user -s "$keychain" login.keychain-db

    # Hardened runtime, timestamped, inside out: every nested executable
    # first, the bundle last. The order is not a style choice — the bundle's
    # signature covers its contents, so signing the bundle before the panel
    # inside it produces a seal over a file that then changes, and
    # notarization rejects the image for a nested unsigned binary. The panel
    # is the second executable this bundle has ever had, and it is the first
    # chance to get this wrong. The helpers before the main executable,
    # for the reason `executables_in_order` gives.
    while IFS= read -r exe; do
      codesign --force --options runtime --timestamp \
        --sign "$APPLE_SIGNING_IDENTITY" "$exe"
    done < <(executables_in_order)
    codesign --force --options runtime --timestamp \
      --sign "$APPLE_SIGNING_IDENTITY" "$app"
    # `--deep` walks into Contents/MacOS, so an unsigned or stale nested
    # binary fails here rather than at the notary.
    codesign --verify --deep --strict --verbose=2 "$app"
    signed=yes
  else
    if require_updater; then
      echo "release requires a Developer ID signature: no Apple certificate or identity in the environment" >&2
      exit 2
    fi
    # No identity, so an ad-hoc signature instead of none at all.
    #
    # This buys nothing with Gatekeeper: an ad-hoc signature is not a
    # Developer ID and the app is still refused on a fresh Mac. What it buys
    # is the *wording*, and the wording is the difference between a
    # person who can proceed and one who cannot. A quarantined bundle
    # with no signature at all is reported on Apple silicon as "HopSense.app
    # is damaged and can't be opened. You should move it to the Trash",
    # which offers no way forward and reads as a corrupt download. Signed
    # ad-hoc, the same bundle gives the unidentified-developer refusal, which
    # right-click > Open and the xattr lines below can get past. Found by
    # Installing the DMG on a fresh Mac, 2026-09-09.
    # Inside out here too. `--deep` would cover the nested executables, but
    # it is deprecated for signing and this is the one place where a change
    # in its behaviour would produce a bundle that looks signed and carries
    # an unsigned binary.
    if adhoc_sign_executables && codesign --force --deep --sign - "$app"; then
      codesign --verify --deep --strict "$app"
      signed=ad-hoc
    else
      echo "ad-hoc signing failed; the bundle carries no signature at all" >&2
      signed=no
    fi
    echo "no Apple certificate in the environment: building UNSIGNED (${signed})"
  fi

  # 3. The disk image. With dmgbuild (pinned by hash, dmg/requirements.txt,
  # installed by the release's signing job), a laid-out window: the app, an
  # arrow and Applications (dmg/layout.json, the background drawn by
  # tools/gen-dmg-background.mjs), so the drag to Applications is the obvious
  # move (2026-10-06: a copy opened straight from its disk image could
  # neither update nor start at login). It writes the window's .DS_Store
  # itself, with no Finder scripting to hang on a CI runner. The volume is
  # named without the version, which the window's background alias needs;
  # the file name still carries it. Without dmgbuild, the plain image this
  # always was: the app and the usual /Applications symlink.
  mkdir -p "$out_dir/dmg"
  cp -R "$app" "$out_dir/dmg/"
  if command -v dmgbuild >/dev/null 2>&1; then
    layout="agent/packaging/macos/dmg"
    cp "$layout/background.png" "$layout/background@2x.png" "$out_dir/dmg/"
    sed "s/\"HopSense/\"$name/g" "$layout/layout.json" > "$out_dir/dmg/layout.json"
    dmg_abs="$(cd "$(dirname "$dmg")" && pwd)/$(basename "$dmg")"
    (cd "$out_dir/dmg" && dmgbuild -s layout.json "$name" "$dmg_abs") >/dev/null
  else
    ln -s /Applications "$out_dir/dmg/Applications"
    hdiutil create -volname "$name $version" -srcfolder "$out_dir/dmg" \
      -ov -format UDZO "$dmg" >/dev/null
  fi
  rm -rf "$out_dir/dmg"
  if [ "$signed" = yes ]; then
    codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$dmg"
    # The app as a person takes it out of the image (dragged, or moved by
    # the app itself with ditto, which keeps what Finder keeps) must pass the
    # check the updater makes on an installed app, a strict codesign verify.
    # dmgbuild's hide_extension left Finder information on the bundle, which
    # fails it: no copy installed from 0.1.56's image could have updated
    # (2026-10-06).
    check=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hopsense-dmg.XXXXXX")
    hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$check/volume" "$dmg" >/dev/null
    ditto "$check/volume/$name.app" "$check/$name.app"
    hdiutil detach "$check/volume" -quiet
    if ! codesign --verify --deep --strict "$check/$name.app"; then
      echo "the app copied out of $dmg fails the updater's strict check" >&2
      exit 1
    fi
    rm -rf "$check"
  fi
  state_set signed "$signed"
  state_set notarized no
  state_set archive no
}

# --- 4. Notarize and staple -------------------------------------------------

stage_notarize() {
  load
  [ -f "$dmg" ] || { echo "no image at $dmg: run --stage sign first" >&2; exit 2; }
  local notarized=no key_path="${APPLE_API_KEY_PATH:-}"
  if [ "$(state_get signed)" = yes ]; then
    if [ -z "$key_path" ] && [ -n "${APPLE_API_KEY_CONTENT:-}" ]; then
      # Not `local`, for the same reason as the keychain's directory.
      work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hopsense-notary.XXXXXX")
      trap 'rm -rf "$work"' EXIT
      key_path="$work/api-key.p8"
      (umask 077; printf '%s\n' "$APPLE_API_KEY_CONTENT" > "$key_path")
    fi
    if [ -n "$key_path" ] && [ -n "${APPLE_API_KEY:-}" ] \
       && [ -n "${APPLE_API_ISSUER:-}" ]; then
      xcrun notarytool submit "$dmg" --wait \
        --key "$key_path" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER"
      xcrun stapler staple "$dmg"
      xcrun stapler validate "$dmg"
      notarized=yes
    else
      echo "signed but not notarized: no App Store Connect key in the environment"
    fi
  fi
  if require_updater && [ "$notarized" != yes ]; then
    echo "release requires a notarized image: signed=$(state_get signed), notary key incomplete" >&2
    exit 2
  fi
  # The update archive carries the complete, stapled application. A DMG's
  # ticket alone would leave an update downloaded without that DMG unstapled.
  if [ "$notarized" = yes ] && [ "$(state_get updater)" = yes ] && [ "$(state_get update_key)" = yes ]; then
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
  fi
  state_set notarized "$notarized"
}

# --- 5. The update archive --------------------------------------------------

stage_archive() {
  load
  rm -f "$archive" "$archive.sig"
  local made=no
  # Updates are per chip: the universal bundle is for the first download.
  if [ "$arch" = universal ]; then
    state_set archive no
    return 0
  fi
  if [ "$(state_get updater)" = yes ] && [ "$(state_get update_key)" = yes ] \
     && [ "$(state_get notarized)" = yes ]; then
    codesign --verify --deep --strict "$app"
    # No AppleDouble pseudo-files: the application ticket is a file inside
    # the bundle, and all executable files must remain ordinary tar entries.
    COPYFILE_DISABLE=1 tar --format ustar -czf "$archive" -C "$out_dir" "$name.app"
    made=yes
  fi
  if require_updater && [ "$made" != yes ]; then
    echo "release requires an update archive: updater=$(state_get updater) key=$(state_get update_key) notarized=$(state_get notarized)" >&2
    exit 2
  fi
  state_set archive "$made"
}

# --- 6. The update signature ------------------------------------------------

stage_sign_update() {
  check_name "$name"
  [ -f "$(state_file)" ] || { echo "no $(state_file)" >&2; exit 2; }
  version=$(state_get version)
  arch=$(state_get arch)
  archive="$out_dir/$(stem).app.tar.gz"
  rm -f "$archive.sig"
  [ "$arch" != universal ] || return 0
  if [ "$(state_get archive)" != yes ]; then
    if require_updater; then
      echo "release requires an update archive to sign for $name" >&2; exit 2
    fi
    return 0
  fi
  [ -f "$archive" ] || { echo "no archive at $archive" >&2; exit 2; }
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || { echo "no updater signing key" >&2; exit 2; }
  if [ -n "${TAURI_CLI:-}" ]; then
    "$TAURI_CLI" signer sign "$archive"
  else
    cargo tauri signer sign "$archive"
  fi
  [ -s "$archive.sig" ] || { echo "the signer left no signature at $archive.sig" >&2; exit 2; }
}

# --- 7. Verify and report ---------------------------------------------------

# Gatekeeper's verdict on the image, bounded. spctl asks Apple online and
# can wait on that for as long as the network lets it: in CI on the Mac
# Studio it hung 25 minutes on 0.1.61's push and 13 on the next one, both on
# 2026-10-09, holding the whole job until it was killed. macOS has no
# timeout(1); perl's alarm ends it, and an answer that never came is a
# failure.
assess() {
  perl -e 'alarm shift; exec @ARGV' 120 spctl --assess --type install --verbose=4 "$1"
}

stage_verify() {
  load
  [ -f "$dmg" ] || { echo "no image at $dmg" >&2; exit 2; }
  local signed notarized update_ready=no
  signed=$(state_get signed)
  notarized=$(state_get notarized)
  if [ "$(state_get archive)" = yes ]; then
    [ -s "$archive" ] && [ -s "$archive.sig" ] || {
      echo "the update archive or its signature is missing: $archive" >&2; exit 2; }
    # The helper this bundle ships, with the public key compiled into it:
    # a signature the installed app would refuse fails here, before anyone
    # publishes it, and a mismatched key pair is caught the same way.
    "$app/Contents/MacOS/hopsense-updater" --verify-archive "$archive" "$archive.sig" --bundle "$app"
    update_ready=yes
  elif [ "$arch" = universal ]; then
    # No archive of its own: what it needs is a helper that can verify the
    # per-chip archives it will update to.
    update_ready=$(state_get update_key)
  fi
  if require_updater && [ "$update_ready" != yes ]; then
    echo "release requires a signed, notarized macOS update archive and a configured verification key" >&2
    exit 2
  fi

  # Say what came out, what Gatekeeper makes of it, and how to get past it.
  #
  # The marker is for the release job, which runs on Linux and so cannot ask
  # codesign anything: it decides from this whether the notes tell people to
  # strip the quarantine flag or simply to open the DMG. Wrong-in-direction
  # release notes are their own bug, and the packager is the only thing here
  # that knows what it actually did.
  printf 'signed=%s\nnotarized=%s\npanel=%s\nupdater=%s\narch=%s\n' "$signed" "$notarized" "$(state_get panel)" "$update_ready" "$arch" \
    > "$out_dir/signing.txt"
  echo
  echo "app:  $app"
  echo "dmg:  $dmg  ($(du -h "$dmg" | cut -f1))"
  # The panel roughly doubles the image, and a size that moves without a
  # reason is a thing somebody has to go and find out about. Said here, in
  # the packager, because the release job runs on Linux and cannot look.
  echo "contents:"
  for exe in "$app/Contents/MacOS/"*; do
    echo "  $(basename "$exe")  $(du -h "$exe" | cut -f1)"
  done
  if [ "$signed" = ad-hoc ]; then
    echo "signed: ad-hoc (no Apple certificate)   notarized: $notarized"
  else
    echo "signed: $signed   notarized: $notarized"
  fi
  if [ "$notarized" = yes ]; then
    assess "$dmg"
  else
    # Expected to say "rejected" without a Developer ID. Not a failure: it is
    # the accurate report, and the install notes carry the same warning.
    assess "$dmg" || true
    echo
    echo "NOT NOTARIZED: macOS will refuse this app on a machine that downloaded"
    echo "it, because the browser sets the quarantine attribute on the DMG and"
    echo "everything that comes out of it. The three lines that get past it,"
    echo "after dragging the app to Applications:"
    echo
    echo "  xattr -dr com.apple.quarantine ~/Downloads/$(basename "$dmg")"
    echo "  xattr -dr com.apple.quarantine /Applications/$name.app"
    echo "  open /Applications/$name.app"
    echo
    echo "The first line is the one people miss: the flag lands on the DMG"
    echo "first and is inherited by whatever is copied out of it."
  fi
}

# Every stage after `assemble` in a subshell of its own, so a trap a stage
# sets (the keychain, the notary key file) fires when that stage ends rather
# than at the end of the whole run. `assemble` runs in this shell because it
# is where the brand name is learned.
run() { ( "stage_${1//-/_}" ); }

case "$stage" in
  all)
    stage_assemble
    for next in sign notarize archive sign-update verify; do
      run "$next"
    done
    ;;
  assemble) stage_assemble ;;
  *) run "$stage" ;;
esac

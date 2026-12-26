#!/usr/bin/env bash
# Build a universal app or sign a private copy of an existing one.
set -euo pipefail
umask 077

usage() {
  cat <<'HELP'
Usage: scripts/build-signed-dmg.sh [--notarize]

SIGNING_IDENTITY   Developer ID Application certificate name. If omitted,
                   use the sole available Developer ID Application identity.
APP_PATH           Optional prebuilt universal app bundle.
OUTPUT_DIR         Destination parent (default target/macos-distribution).
NOTARY_PROFILE     Keychain profile for --notarize. Falls back to the name in
                   ~/.config/ytdlprustygui/notary-profile (one line of text).

The default signs the app and DMG locally. Use --notarize to submit both
to Apple, staple the tickets and verify Gatekeeper acceptance.
HELP
}

fail() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

notarize=false
(( $# <= 1 )) || fail "Expected at most one argument."
case "${1:-}" in
  --help|-h) usage; exit 0 ;;
  --notarize) notarize=true ;;
  '') ;;
  *) usage >&2; exit 2 ;;
esac
[[ $(uname -s) == Darwin ]] || fail "Build on macOS with Xcode installed."
if $notarize; then
  profile=${NOTARY_PROFILE:-}
  if [[ -z "$profile" ]]; then
    profile_file="$HOME/.config/ytdlprustygui/notary-profile"
    [[ -f "$profile_file" ]] || fail "Set NOTARY_PROFILE or save its name in $profile_file."
    profile=$(awk 'NR != 1 || /[[:cntrl:]]/ {exit 1} {print}' "$profile_file") || fail "Expected one plain text profile name in $profile_file."
  fi
  [[ "$profile" =~ [^[:space:]] && ! "$profile" =~ [[:cntrl:]] ]] || fail "Expected a single notarytool profile name."
fi
identity=${SIGNING_IDENTITY:-}
if [[ -z "$identity" ]]; then
  identities=$(/usr/bin/security find-identity -v -p codesigning)
  identity=$(sed -n 's/^[[:space:]]*[0-9][0-9]*) [[:xdigit:]]* "\(Developer ID Application: .*\)"$/\1/p' <<< "$identities")
  [[ -n "$identity" ]] || fail "No Developer ID Application identity found. Check the signing certificate and private key."
  [[ "$identity" != *$'\n'* ]] || fail "Several Developer ID Application identities found. Set SIGNING_IDENTITY."
fi
[[ "$identity" == 'Developer ID Application: '?* && ! "$identity" =~ [[:cntrl:]] ]] || fail "Set SIGNING_IDENTITY to the full Developer ID Application certificate name."

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$repo_root"
output=${OUTPUT_DIR:-"$repo_root/target/macos-distribution"}
version=$(/usr/bin/plutil -extract version raw -o - tauri.conf.json)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Expected a numeric release version in tauri.conf.json."
identifier=$(/usr/bin/plutil -extract identifier raw -o - tauri.conf.json)
app_name='YT-DLP Rusty GUI.app'
app_source=${APP_PATH:-}
if [[ -z "$app_source" ]]; then
  export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$repo_root/target"}
  # Only the explicit notarization step below may submit a package to Apple.
  cargo tauri build --target universal-apple-darwin --bundles app --no-sign -- --locked
  app_source="$CARGO_TARGET_DIR/universal-apple-darwin/release/bundle/macos/$app_name"
fi

check_bundle() {
  local bundle=$1 info="$1/Contents/Info.plist" archs
  [[ -d "$bundle" && ! -L "$bundle" && -f "$info" && ! -L "$info" ]] || fail "Expected an app bundle at $bundle"
  [[ $(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$info") == "$identifier" ]] || fail "Wrong app identifier."
  [[ $(/usr/bin/plutil -extract CFBundleShortVersionString raw -o - "$info") == "$version" ]] || fail "App version does not match tauri.conf.json."
  [[ $(/usr/bin/plutil -extract CFBundleExecutable raw -o - "$info") == ytdlprustygui ]] || fail "Wrong app executable."
  [[ -z $(/usr/bin/find "$bundle" -type l -print -quit) ]] || fail "Unexpected symbolic link in app bundle."
  archs=$(/usr/bin/lipo -archs "$bundle/Contents/MacOS/ytdlprustygui")
  [[ " $archs " == *' arm64 '* && " $archs " == *' x86_64 '* ]] || fail "Expected a universal app with arm64 and x86_64. Found $archs."
}

check_bundle "$app_source"
app_source=$(cd "$app_source" && pwd -P)
mkdir -p "$output"
output=$(cd "$output" && pwd -P)
[[ "$output/" != "$app_source/"* ]] || fail "Choose an output directory outside the app."
run_dir=$(mktemp -d "$output/Rusty-GUI-$version-XXXXXXXX")
printf 'Build directory %s\n' "$run_dir"
app="$run_dir/$app_name"
dmg="$run_dir/YT-DLP-Rusty-GUI-$version-universal.dmg"
stage="$run_dir/staging"
mount=""
mkdir "$stage"
mounted=false
cleanup() {
  if $mounted; then
    /usr/bin/hdiutil detach "$mount" || printf 'Detach the volume at %s manually.\n' "$mount" >&2
  fi
  if [[ -n "$mount" ]]; then rmdir "$mount" 2>/dev/null || true; fi
}
trap cleanup EXIT

verify_signature() {
  local details
  /usr/bin/codesign --verify --strict --deep --all-architectures --verbose=2 "$1"
  details=$(/usr/bin/codesign -d --verbose=4 "$1" 2>&1)
  grep -Fxq "Authority=$identity" <<< "$details" || fail "Unexpected signing certificate on $1"
  grep -q '^Timestamp=' <<< "$details" || fail "Missing secure timestamp on $1"
  if [[ "$1" == *.app ]]; then
    grep -q 'flags=.*runtime' <<< "$details" || fail "Missing hardened runtime on $1"
  fi
}

submit() {
  local receipt=$2
  /usr/bin/xcrun notarytool submit "$1" --keychain-profile "$profile" \
    --wait --output-format json > "$receipt"
  cat "$receipt"
  [[ $(/usr/bin/plutil -extract status raw -o - "$receipt") == Accepted ]] || fail "Apple did not accept the submission. See $receipt"
}

verify_notarized() {
  local assessment
  /usr/bin/xcrun stapler validate "$1"
  if ! assessment=$(/usr/sbin/spctl --assess --verbose=4 "${@:2}" "$1" 2>&1); then
    printf '%s\n' "$assessment" >&2
    fail "Gatekeeper rejected $1"
  fi
  printf '%s\n' "$assessment"
  grep -Fxq 'source=Notarized Developer ID' <<< "$assessment" || fail "Gatekeeper did not confirm notarization on $1"
}

# Developer ID signing is confined to a fresh copy of the Tauri bundle.
/usr/bin/ditto "$app_source" "$app"
check_bundle "$app"
/usr/bin/codesign --force --options runtime --timestamp --sign "$identity" "$app"
verify_signature "$app"
if $notarize; then
  archive="$run_dir/app.zip"
  /usr/bin/ditto -c -k --keepParent "$app" "$archive"
  submit "$archive" "$run_dir/app-notary.json"
  /usr/bin/xcrun stapler staple "$app"
  verify_signature "$app"
  verify_notarized "$app" --type execute
  rm "$archive"
fi

/usr/bin/ditto "$app" "$stage/$app_name"
ln -s /Applications "$stage/Applications"
/usr/bin/hdiutil create -srcfolder "$stage" -volname 'YT-DLP Rusty GUI' -format UDZO -fs HFS+ "$dmg"
/usr/bin/codesign --timestamp --sign "$identity" "$dmg"
verify_signature "$dmg"
if $notarize; then
  submit "$dmg" "$run_dir/dmg-notary.json"
  /usr/bin/xcrun stapler staple "$dmg"
  verify_signature "$dmg"
  verify_notarized "$dmg" --type open --context context:primary-signature
fi

/usr/bin/hdiutil verify "$dmg"
# macOS can refuse to mount a disk image under an external build volume.
mount=$(mktemp -d /private/tmp/rusty-dmg-check.XXXXXXXX)
/usr/bin/hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$dmg"
mounted=true
check_bundle "$mount/$app_name"
verify_signature "$mount/$app_name"
[[ $(readlink "$mount/Applications") == /Applications ]] || fail "Missing Applications shortcut."
if $notarize; then
  verify_notarized "$mount/$app_name" --type execute
fi
/usr/bin/hdiutil detach "$mount"
mounted=false
rmdir "$mount"
mount=""
rm -rf "$stage"
(
  cd "$run_dir"
  /usr/bin/shasum -a 256 "${dmg##*/}" > SHA256SUMS
  /usr/bin/shasum -a 256 -c SHA256SUMS
)
if $notarize; then
  printf 'Signed and notarized DMG %s\n' "$dmg"
else
  printf 'Signed DMG %s\nUse --notarize for Apple notarization and Gatekeeper checks.\n' "$dmg"
fi

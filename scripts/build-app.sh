#!/usr/bin/env bash
# Build ide_2.app — a double-clickable macOS app you can also send to others.
#
#   scripts/build-app.sh            universal app (Apple Silicon + Intel) + DMG
#   scripts/build-app.sh --native   this Mac's architecture only (faster)
#
# Output:
#   target/release/ide_2.app
#   dist/ide_2-<version>.dmg        drag-to-Applications disk image to share
#
# Signing: ad-hoc by default, which runs anywhere but makes Gatekeeper ask
# the recipient once (see the README in the DMG). With an Apple Developer ID
# the app is signed properly, and notarized when a notarytool profile is set:
#   IDE2_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)" \
#   IDE2_NOTARY_PROFILE=my-profile scripts/build-app.sh
# (create the profile once with `xcrun notarytool store-credentials`).

set -euo pipefail
cd "$(dirname "$0")/.."

NAME="ide_2"
VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
COPYRIGHT="$(grep -m1 '^Copyright' LICENSE)"
APP="target/release/$NAME.app"
WORK="target/app-build"
mkdir -p "$WORK" dist

# Runs on macOS 11 (Big Sur) and later.
export MACOSX_DEPLOYMENT_TARGET=11.0
# Keep this machine's paths (and the user name in them) out of the binary:
# panic locations and C asserts embed source paths.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/ide2"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/build -ffile-prefix-map=$PWD=/ide2"

if [[ "${1:-}" == "--native" ]]; then
    TARGETS=("$(rustc -vV | sed -n 's/^host: //p')")
else
    TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
fi

BINS=()
# The extension host as its own small program (the editor can also run it
# from its own binary, at a few MB more per host process).
HOST_BINS=()
for t in "${TARGETS[@]}"; do
    rustup target add "$t" >/dev/null 2>&1 || true
    echo "→ cargo build --release --target $t"
    cargo build --release -p ide-app -p ide-exthost --target "$t"
    BINS+=("target/$t/release/ide2")
    HOST_BINS+=("target/$t/release/ide2-exthost")
done

echo "→ $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
if [[ ${#BINS[@]} -gt 1 ]]; then
    lipo -create -output "$APP/Contents/MacOS/ide2" "${BINS[@]}"
else
    cp "${BINS[0]}" "$APP/Contents/MacOS/ide2"
fi
chmod +x "$APP/Contents/MacOS/ide2"
if [[ ${#HOST_BINS[@]} -gt 1 ]]; then
    lipo -create -output "$APP/Contents/MacOS/ide2-exthost" "${HOST_BINS[@]}"
else
    cp "${HOST_BINS[0]}" "$APP/Contents/MacOS/ide2-exthost"
fi
chmod +x "$APP/Contents/MacOS/ide2-exthost"

# Every library must be one macOS ships, or the app won't start elsewhere.
# (Library lines are tab-indented; the rest are per-architecture headers.)
FOREIGN="$(otool -L "$APP/Contents/MacOS/ide2" "$APP/Contents/MacOS/ide2-exthost" | grep -E $'^\t' | grep -vE '/System/Library/|/usr/lib/' || true)"
if [[ -n "$FOREIGN" ]]; then
    echo "✗ the binary links libraries other Macs don't have:" >&2
    echo "$FOREIGN" >&2
    exit 1
fi

# App icon.
ICONSET="$WORK/AppIcon.iconset"
rm -rf "$ICONSET" && mkdir -p "$ICONSET"
swift scripts/make-icon.swift "$WORK/icon-1024.png"
for s in 16 32 128 256 512; do
    sips -z $s $s "$WORK/icon-1024.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    d=$((s * 2))
    sips -z $d $d "$WORK/icon-1024.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

# Licences: ide_2's own, every library linked in, and the bundled icon fonts
# (Codicons: CC BY 4.0, Seti: MIT).
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
python3 scripts/third-party-licenses.py "$APP/Contents/Resources/THIRD-PARTY-LICENSES.txt"
cp crates/app/assets/icons/NOTICE.md "$APP/Contents/Resources/NOTICE.md"
cp crates/app/assets/icons/LICENSE-codicons.txt "$APP/Contents/Resources/LICENSE-codicons.txt"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTD/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>           <string>en</string>
    <key>CFBundleExecutable</key>                  <string>ide2</string>
    <key>CFBundleIconFile</key>                    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>                  <string>dev.ide2.app</string>
    <key>CFBundleInfoDictionaryVersion</key>       <string>6.0</string>
    <key>CFBundleName</key>                        <string>$NAME</string>
    <key>CFBundleDisplayName</key>                 <string>$NAME</string>
    <key>CFBundlePackageType</key>                 <string>APPL</string>
    <key>CFBundleShortVersionString</key>          <string>$VERSION</string>
    <key>CFBundleVersion</key>                     <string>$VERSION</string>
    <key>LSApplicationCategoryType</key>           <string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key>              <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>NSHumanReadableCopyright</key>            <string>$COPYRIGHT</string>
    <key>NSHighResolutionCapable</key>             <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>NSPrincipalClass</key>                    <string>NSApplication</string>
    <key>NSRequiresAquaSystemAppearance</key>      <false/>
    <!-- The browser panel previews dev servers (http://localhost:3000) and
         any page the user types. -->
    <key>NSAppTransportSecurity</key>
    <dict>
        <key>NSAllowsArbitraryLoadsInWebContent</key><true/>
        <key>NSAllowsLocalNetworking</key>           <true/>
    </dict>
    <!-- Finder's Open With and the Dock icon accept text and code files and
         folders (an "Alternate" handler: never the default for a type).
         They arrive as application:openURLs: (cli.rs). -->
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>  <string>Text and source code</string>
            <key>CFBundleTypeRole</key>  <string>Editor</string>
            <key>LSHandlerRank</key>     <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.text</string>
                <string>public.plain-text</string>
                <string>public.source-code</string>
                <string>public.script</string>
                <string>public.shell-script</string>
                <string>public.python-script</string>
                <string>public.json</string>
                <string>public.xml</string>
                <string>public.yaml</string>
                <string>net.daringfireball.markdown</string>
                <string>public.data</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key>  <string>Folder</string>
            <key>CFBundleTypeRole</key>  <string>Editor</string>
            <key>LSHandlerRank</key>     <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array><string>public.folder</string></array>
        </dict>
    </array>
</dict>
</plist>
PLIST

# Sign.
if [[ -n "${IDE2_SIGN_IDENTITY:-}" ]]; then
    echo "→ signing with $IDE2_SIGN_IDENTITY"
    codesign --force --deep --options runtime --timestamp --sign "$IDE2_SIGN_IDENTITY" "$APP"
else
    echo "→ ad-hoc signing (no Developer ID)"
    codesign --force --deep --sign - "$APP"
fi
codesign --verify --deep --strict "$APP"

# Disk image: the app, an Applications shortcut, and how to open it.
DMG="dist/$NAME-$VERSION.dmg"
STAGE="$WORK/dmg"
rm -rf "$STAGE" && mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
if [[ -z "${IDE2_SIGN_IDENTITY:-}" ]]; then
cat > "$STAGE/Read me first.txt" <<'TXT'
Installing ide_2
================

1. Drag ide_2 into the Applications folder.
2. Open it from Applications. macOS will say it can't verify the app
   (it isn't from the App Store or an identified developer). Click Done.
3. Open System Settings → Privacy & Security, scroll down to
   "ide_2 was blocked…" and click Open Anyway, then Open.
   (On macOS 14 and earlier you can instead right-click the app → Open.)

You only have to do this once.

Or, in Terminal:   xattr -dr com.apple.quarantine /Applications/ide_2.app

What it uses from your Mac
--------------------------
- git (Xcode Command Line Tools: run `xcode-select --install`) for Source
  Control.
- Node.js for JavaScript/TypeScript language servers and debugging, Python 3
  for Python. Language servers and debug adapters install themselves on first
  use.
- The Claude panel needs Claude Code (`claude`) installed and signed in.
TXT
fi
rm -f "$DMG"
# hdiutil sometimes fails with "Resource busy" on build machines; try again.
for attempt in 1 2 3; do
    hdiutil create -quiet -volname "$NAME $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" && break
    [[ $attempt -lt 3 ]] || { echo "✗ could not make the disk image" >&2; exit 1; }
    sleep 5
done

if [[ -n "${IDE2_SIGN_IDENTITY:-}" ]]; then
    codesign --force --sign "$IDE2_SIGN_IDENTITY" "$DMG"
    if [[ -n "${IDE2_NOTARY_PROFILE:-}" ]]; then
        echo "→ notarizing (a few minutes)"
        xcrun notarytool submit "$DMG" --keychain-profile "$IDE2_NOTARY_PROFILE" --wait
        xcrun stapler staple "$DMG"
    fi
fi

touch "$APP"
echo
echo "✅  $APP  ($(du -sh "$APP" | cut -f1), $(lipo -archs "$APP/Contents/MacOS/ide2"))"
echo "✅  $DMG  ($(du -sh "$DMG" | cut -f1)) — send this one"

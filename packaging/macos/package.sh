#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 OpenCabinet contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Packs OpenCabinet Review for macOS: one universal program (Apple silicon
# and Intel) in an "OpenCabinet Review.app", with Velopack's updater beside
# it, as a disk image with a shortcut to Applications; and the packages
# the updater downloads (a full one and, when the version before is in
# target/releases, a delta with only what changed).
#
# Run on a Mac, from the repository, with vpk installed
# (`dotnet tool install -g vpk --version <VPK_VERSION in review-macos.yml>`),
# after building both targets:
#   cargo build --locked --release -p opencabinet-review-app --target aarch64-apple-darwin
#   cargo build --locked --release -p opencabinet-review-app --target x86_64-apple-darwin
#   packaging/macos/package.sh 1.0.0-beta.1
# It prints the disk image's path; the packages are in target/releases.
#
# The signature is ad hoc: it costs nothing and lets the program run on
# Apple silicon, but it is not Apple's, so the first time macOS asks the
# person to allow it (see docs/install-review.md). Paid signing and
# notarization would remove that; the project does not use them for now.

set -euo pipefail

version="${1:?usage: package.sh VERSION}"
short="${version%%[-+]*}"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$root/target/macos"
app="$work/OpenCabinet Review.app"
releases="$root/target/releases"
out="$root/target/installer/OpenCabinet-Review-$version-macos-universal.dmg"

rm -rf "$work"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$releases" "$(dirname "$out")"
lipo -create -output "$app/Contents/MacOS/opencabinet-review" \
  "$root/target/aarch64-apple-darwin/release/opencabinet-review" \
  "$root/target/x86_64-apple-darwin/release/opencabinet-review"
sed -e "s/@VERSION@/$version/" -e "s/@SHORT_VERSION@/$short/" \
  "$here/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" > /dev/null
cp "$root/LICENSE" "$app/Contents/Resources/LICENSE.txt"

# Velopack adds its updater to the bundle and signs the whole of it; "-"
# is codesign's ad hoc identity. Only the portable copy is made, which
# becomes the disk image: an unsigned .pkg installer would only add a
# second warning.
vpk pack \
  --channel review-osx \
  --packId OpenCabinetReview \
  --packVersion "$version" \
  --packDir "$app" \
  --mainExe opencabinet-review \
  --packTitle "OpenCabinet Review" \
  --packAuthors "OpenCabinet contributors" \
  --signAppIdentity - \
  --noInst \
  --outputDir "$releases"

portable=("$releases"/*-Portable.zip)
stage="$work/stage"
mkdir -p "$stage"
ditto -x -k "${portable[0]}" "$stage"
rm -f "${portable[@]}"
packed=("$stage"/*.app)
codesign --verify --deep --strict "${packed[0]}"
ln -s /Applications "$stage/Applications"
rm -f "$out"
hdiutil create -quiet -volname "OpenCabinet Review" -srcfolder "$stage" \
  -fs HFS+ -format UDZO -ov "$out"
echo "$out"

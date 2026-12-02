#!/usr/bin/env bash
# Build the unsigned/ad-hoc-signed community macOS package and upload it to an
# existing GitHub Release. Official Developer ID builds use the private release
# pipeline and may be uploaded to the same release with an -official suffix.
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
  echo "This script must run on macOS." >&2
  exit 1
fi

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="$REPO_ROOT/pinvou3-app"

node "$REPO_ROOT/scripts/sync-version.mjs" --check
VERSION="$(tr -d '[:space:]' < "$REPO_ROOT/VERSION")"
TAG="${1:-v$VERSION}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  rustup target list --installed | grep -q "^${target}$" || rustup target add "$target"
done

gh release view "$TAG" >/dev/null
# npm ci runs under the shared bounded helper's per-leg budget: a wedged
# registry must fail this leg, not hang the maintainer terminal. The helper
# (not a bare `timeout`) is mandatory here — macOS hosts without coreutils
# resolve `timeout` to nothing useful (the r8 CI incident class).
(cd "$APP_DIR" && bash "$REPO_ROOT/scripts/ci/npm-ci-bounded.sh" 900)
(cd "$APP_DIR" && node scripts/tauri/build.js build --target universal-apple-darwin)

APP_BIN="$APP_DIR/src-tauri/target/universal-apple-darwin/release/bundle/macos/pinvou3.app/Contents/MacOS/pinvou3-tauri"
if [ ! -f "$APP_BIN" ]; then
  echo "Community app binary not found: $APP_BIN" >&2
  exit 1
fi
lipo "$APP_BIN" -verify_arch arm64 x86_64

SOURCE="$APP_DIR/src-tauri/target/universal-apple-darwin/release/bundle/dmg/pinvou3_${VERSION}_universal.dmg"
# 资产名与 release-packages.yml 的官方命名同构(macos-universal 为 Apple 官方
# 对双架构通用二进制的称呼),仅多一个 -community 后缀。
ASSET="$APP_DIR/src-tauri/target/universal-apple-darwin/release/bundle/dmg/pinvou-agent_${VERSION}-macos-universal-community.dmg"
if [ ! -f "$SOURCE" ]; then
  echo "Community dmg not found: $SOURCE" >&2
  exit 1
fi

# Same compression upgrade as release-packages.yml via the shared helper
# (tauri dmg is UDZO at hdiutil's default zlib level 1; ULMO=LZMA usually
# saves another 20-40%; a failed conversion degrades to keeping the original
# dmg) — see scripts/convert-dmg-ulmo.sh.
"$REPO_ROOT/scripts/convert-dmg-ulmo.sh" "$SOURCE"

cp "$SOURCE" "$ASSET"
shasum -a 256 "$ASSET" > "$ASSET.sha256"
gh release upload "$TAG" "$ASSET" "$ASSET.sha256" --clobber
echo "Uploaded community macOS assets to GitHub Release $TAG"

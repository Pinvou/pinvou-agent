#!/usr/bin/env bash
# Build the community Linux package and upload it to an existing GitHub Release.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="$REPO_ROOT/pinvou3-app"

node "$REPO_ROOT/scripts/sync-version.mjs" --check
VERSION="$(tr -d '[:space:]' < "$REPO_ROOT/VERSION")"
TAG="${1:-v$VERSION}"

gh release view "$TAG" >/dev/null
# npm ci runs under the shared bounded helper's per-leg budget: a wedged
# registry must fail this leg, not hang the maintainer terminal (the same
# per-leg discipline every CI npm ci lane carries).
(cd "$APP_DIR" && bash "$REPO_ROOT/scripts/ci/npm-ci-bounded.sh" 900 && npm run build)

# Take the architecture from the artifact the bundler actually produced. The
# build target comes from the host's node/Rust triple, never from dpkg, so dpkg
# was consulted only to rebuild a filename that is already on disk. Where dpkg
# was absent the old `2>/dev/null || echo amd64` default silently guessed amd64,
# and an arm64 non-Debian host then failed here with a misleading
# "Community deb not found" naming a file the build never intended to produce.
DEB_DIR="$APP_DIR/src-tauri/target/release/bundle/deb"
shopt -s nullglob
BUILT=("$DEB_DIR/pinvou3_${VERSION}_"*.deb)
shopt -u nullglob
if [ "${#BUILT[@]}" -ne 1 ]; then
  echo "Expected exactly one $DEB_DIR/pinvou3_${VERSION}_*.deb, found ${#BUILT[@]}" >&2
  if [ -d "$DEB_DIR" ]; then
    ls -la "$DEB_DIR" >&2
  fi
  exit 1
fi
SOURCE="${BUILT[0]}"
ARCH="$(basename "$SOURCE" .deb)"
ARCH="${ARCH#pinvou3_"${VERSION}"_}"
# 资产名与 release-packages.yml 的官方命名同构(版本后用连字符、架构段为 dpkg 名
# amd64/arm64),仅多一个 -community 后缀。
ASSET="$DEB_DIR/pinvou-agent_${VERSION}-linux-${ARCH}-community.deb"

# Same maximum-compression repack as release-packages.yml (data.tar gzip-6 → xz -9).
"$REPO_ROOT/scripts/repack-deb-xz.sh" "$SOURCE"

cp "$SOURCE" "$ASSET"
sha256sum "$ASSET" > "$ASSET.sha256"
gh release upload "$TAG" "$ASSET" "$ASSET.sha256" --clobber
echo "Uploaded community Linux assets to GitHub Release $TAG"

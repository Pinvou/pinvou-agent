#!/usr/bin/env bash
# CI/reviewer helper: materialize one platform's first-use connector artifacts
# directly from connectors.lock.json and verify archive + executable hashes.
# Release builds never call this script and never embed these binaries.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
cache_root="${XDG_CACHE_HOME:-${HOME}/.cache}/pinvou/connectors"
check_only=false
platform=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --platform) platform="${2:?--platform 需要参数}"; shift 2 ;;
    --check) check_only=true; shift ;;
    *) echo "usage: $0 [--platform <id>] [--check]" >&2; exit 2 ;;
  esac
done

if [[ -z "$platform" ]]; then
  case "$(uname -s)-$(uname -m)" in
    Linux-aarch64 | Linux-arm64) platform="linux-arm64" ;;
    Linux-x86_64) platform="linux-x64" ;;
    Linux-loongarch64) platform="linux-loong64" ;;
    Darwin-arm64) platform="darwin-arm64" ;;
    Darwin-x86_64) platform="darwin-x64" ;;
    *) echo "无法探测连接器平台，请显式传 --platform" >&2; exit 2 ;;
  esac
fi

case "$platform" in
  linux-arm64) platform_resources="linux/aarch64"; suffix="" ;;
  linux-x64) platform_resources="linux/x86_64"; suffix="" ;;
  darwin-arm64) platform_resources="macos/aarch64"; suffix="" ;;
  darwin-x64) platform_resources="macos/x86_64"; suffix="" ;;
  windows-x64) platform_resources="windows/x86_64"; suffix=".exe" ;;
  # Explicit-unsupported (not a generic unknown-platform error): connector
  # vendors have not published loongarch64 builds yet, so the missing
  # artifacts must be reported as such instead of surfacing as a lock-file
  # error or a failed download deep in the fetch loop.
  # platform values follow the Node arch spelling (linux-x64/linux-arm64,
  # hence loong64 rather than the kernel's loongarch64 machine name).
  linux-loong64) echo "connectors are not yet published for linux-loong64" >&2; exit 1 ;;
  *) echo "未知连接器平台: $platform" >&2; exit 2 ;;
esac

lock="$repo_root/pinvou3-app/src-tauri/resources/platforms/$platform_resources/bundle/connectors/connectors.lock.json"
destination="$(dirname "$lock")/$platform/bin"

if [[ ! -f "$lock" ]]; then
  echo "missing connector lock: $lock" >&2
  exit 1
fi

required_commands=(node curl tar install mktemp)
windows_zip_tar=""
# Git Bash may lack unzip. Windows' system tar uses libarchive and can extract
# ZIP files even when the tar on Git Bash's PATH is GNU tar.
# --check only re-hashes files already on disk, so it never needs an extractor.
# Scope the probe to the url field, which is what extract_archive keys off; any
# other value ending in .zip (a name, a version) must not demand an extractor.
if ! "$check_only" && grep -qE '"url"[[:space:]]*:[[:space:]]*"[^"]*\.zip"' "$lock"; then
  windows_root="${SYSTEMROOT:-${SystemRoot:-}}"
  if [[ "${OS:-}" == Windows_NT && -n "$windows_root" ]] &&
    ! command -v unzip >/dev/null 2>&1 && command -v cygpath >/dev/null 2>&1; then
    native_tar="$(cygpath -u "$windows_root")/System32/tar.exe"
    if [[ -x "$native_tar" ]]; then
      windows_zip_tar="$native_tar"
    fi
  fi
  if [[ -z "$windows_zip_tar" ]]; then
    required_commands+=(unzip)
  fi
fi
for command_name in "${required_commands[@]}"; do
  command -v "$command_name" >/dev/null || {
    echo "missing required command: $command_name" >&2
    exit 1
  }
done

compute_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

verify_file() {
  if [[ -f "$1" ]] && [[ "$(compute_sha256 "$1")" == "$2" ]]; then
    return 0
  fi
  # The three real call sites (the --check gate, the post-download recheck
  # and the pre-install binary check) run bare under `set -e`, so the
  # mismatch diagnostic must live here or the script exits with no output;
  # the pre-download cache probe silences it with >/dev/null 2>&1.
  # An unreadable file is an I/O failure, not a hash difference, so it gets
  # its own message instead of a misleading "mismatch ... actual )".
  if [[ ! -f "$1" ]]; then
    echo "sha256 check failed: $1 is missing (expected $2)" >&2
  elif [[ ! -r "$1" ]]; then
    echo "sha256 check failed: $1 is not readable (expected $2)" >&2
  else
    echo "sha256 mismatch: $1 (expected $2, actual $(compute_sha256 "$1"))" >&2
  fi
  return 1
}

names=()
versions=()
urls=()
archive_hashes=()
binary_hashes=()
while IFS=$'\t' read -r name version url archive_hash binary_hash; do
  names+=("$name")
  versions+=("$version")
  urls+=("$url")
  archive_hashes+=("$archive_hash")
  binary_hashes+=("$binary_hash")
done < <(node -e '
  const fs = require("node:fs");
  const lock = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
  if (lock.schemaVersion !== 1 || lock.platform !== process.argv[2]) process.exit(3);
  for (const item of lock.artifacts) {
    console.log([item.name, item.version, item.url, item.archiveSha256, item.binarySha256].join("\t"));
  }
' "$lock" "$platform")

[[ "${#names[@]}" -eq 3 ]] || { echo "连接器 lock 必须恰含 3 个 artifact" >&2; exit 1; }

if "$check_only"; then
  for index in "${!names[@]}"; do
    verify_file "$destination/${names[$index]}$suffix" "${binary_hashes[$index]}"
  done
  echo "$platform connector binaries match connectors.lock.json"
  exit 0
fi

mkdir -p "$cache_root" "$destination"
work_dir="$(mktemp -d)"
trap 'rm -rf -- "$work_dir"' EXIT

fetch_archive() {
  local url="$1" archive="$2" expected="$3"
  if ! verify_file "$archive" "$expected" >/dev/null 2>&1; then
    curl --fail --location --retry 4 --retry-all-errors --connect-timeout 15 --max-time 600 --output "$archive.part" "$url"
    verify_file "$archive.part" "$expected"
    mv "$archive.part" "$archive"
  fi
}

extract_archive() {
  local archive="$1" dest="$2"
  mkdir -p "$dest"
  if [[ "$archive" == *.zip ]]; then
    if [[ -n "$windows_zip_tar" ]]; then
      "$windows_zip_tar" -xf "$(cygpath -aw "$archive")" -C "$(cygpath -aw "$dest")"
    else
      unzip -q -o "$archive" -d "$dest"
    fi
  else
    tar xzf "$archive" -C "$dest"
  fi
}

for index in "${!names[@]}"; do
  name="${names[$index]}"
  version="${versions[$index]}"
  url="${urls[$index]}"
  ext="tar.gz"
  [[ "$url" == *.zip ]] && ext="zip"
  archive="$cache_root/$name-$platform-$version.$ext"
  unpacked="$work_dir/$name"
  fetch_archive "$url" "$archive" "${archive_hashes[$index]}"
  extract_archive "$archive" "$unpacked"
  case "$name" in
    dws) source_binary="$unpacked/dws$suffix" ;;
    lark-cli) source_binary="$unpacked/lark-cli$suffix" ;;
    wecom-cli) source_binary="$unpacked/package/bin/wecom-cli$suffix" ;;
    *) echo "未知连接器 artifact: $name" >&2; exit 1 ;;
  esac
  verify_file "$source_binary" "${binary_hashes[$index]}"
  install -m 0755 "$source_binary" "$destination/$name$suffix"
done

"$0" --platform "$platform" --check
echo "Verified pinned $platform connector binaries in $destination"

#!/bin/sh
# AgentHub CLI installer.
# Usage: curl -fsSL https://hub.sieralabs.com/install.sh | sh
# Optional environment:
#   AGHUB_VERSION=v1.2.3       install a specific release tag (default: latest)
#   AGHUB_INSTALL_DIR=/path    install somewhere other than ~/.local/bin

set -eu

die() {
  echo "aghub install: $*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

need_cmd uname
need_cmd tar
need_cmd awk
need_cmd mktemp
if command -v curl >/dev/null 2>&1; then
  download() {
    curl -fsSL "$1" -o "$2"
  }
elif command -v wget >/dev/null 2>&1; then
  download() {
    wget -qO "$2" "$1"
  }
else
  die "curl or wget is required"
fi

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Linux) os_part=linux ;;
  Darwin) os_part=apple-darwin ;;
  *) die "unsupported operating system: $os (use WSL2 on Windows)" ;;
esac
case "$arch" in
  x86_64|amd64) arch_part=x86_64 ;;
  arm64|aarch64) arch_part=aarch64 ;;
  *) die "unsupported CPU architecture: $arch" ;;
esac

case "$os_part" in
  linux) target="${arch_part}-unknown-linux-gnu" ;;
  apple-darwin) target="${arch_part}-apple-darwin" ;;
esac
asset="aghub-${target}.tar.gz"

version=${AGHUB_VERSION:-latest}
case "$version" in
  ''|*[!A-Za-z0-9._-]*) die "invalid AGHUB_VERSION value" ;;
esac

if [ "$version" = latest ]; then
  download_base="https://github.com/0xcuy/AgentHub/releases/latest/download"
else
  download_base="https://github.com/0xcuy/AgentHub/releases/download/$version"
fi
asset_url="$download_base/$asset"
sums_url="$download_base/SHA256SUMS"

if [ -n "${AGHUB_INSTALL_DIR:-}" ]; then
  install_dir=$AGHUB_INSTALL_DIR
else
  install_dir=${HOME:?'HOME is not set'}/.local/bin
fi
[ -n "$install_dir" ] || die "invalid empty install directory"

tmp_dir=$(mktemp -d 2>/dev/null || mktemp -d -t aghub-install)
tmp_target=
cleanup() {
  rm -rf "$tmp_dir"
  if [ -n "$tmp_target" ]; then
    rm -f "$tmp_target"
  fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

archive="$tmp_dir/$asset"
sums="$tmp_dir/SHA256SUMS"
echo "Downloading $asset_url"
download "$asset_url" "$archive" || die "download failed for $asset"
download "$sums_url" "$sums" || die "SHA256SUMS is required but could not be downloaded"

expected=$(awk -v file="$asset" '$2 == file { print $1; exit }' "$sums")
if [ -z "$expected" ] || [ "${#expected}" -ne 64 ]; then
  die "SHA256SUMS does not contain a valid checksum for $asset"
fi

if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$archive" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$archive" | awk '{ print $1 }')
else
  die "sha256sum or shasum is required to verify the download"
fi
[ "$actual" = "$expected" ] || die "checksum mismatch for $asset"

mkdir "$tmp_dir/extract"
tar -xzf "$archive" -C "$tmp_dir/extract" aghub 2>/dev/null || die "release archive does not contain aghub"
[ -f "$tmp_dir/extract/aghub" ] || die "release archive does not contain aghub"

mkdir -p "$install_dir" 2>/dev/null || die "cannot create install directory $install_dir"
[ -w "$install_dir" ] || die "install directory is not writable: $install_dir (set AGHUB_INSTALL_DIR or fix permissions)"

tmp_target="$install_dir/.aghub.tmp.$$"
cp "$tmp_dir/extract/aghub" "$tmp_target" || die "cannot copy aghub into $install_dir"
chmod 0755 "$tmp_target" || die "cannot mark aghub executable"
mv -f "$tmp_target" "$install_dir/aghub" || die "cannot install aghub into $install_dir"

echo "Installed aghub to $install_dir/aghub"
case ":$PATH:" in
  *":$install_dir:"*) ;;
  *) echo "Add $install_dir to PATH, then run: aghub version" ;;
esac
echo "Next: aghub init claude-code --url https://hub.sieralabs.com"

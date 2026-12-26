#!/bin/sh
# Installs the latest kantui release for this machine.
#   curl -fsSL https://raw.githubusercontent.com/kodin00/kantui/master/install.sh | sh
# Set KANTUI_INSTALL_DIR to choose where the binary goes.
set -eu

REPO="kodin00/kantui"

os=$(uname -s)
arch=$(uname -m)

case "$os" in
  Linux) os_part="unknown-linux-musl" ;;
  Darwin) os_part="apple-darwin" ;;
  *) echo "kantui: unsupported OS '$os' (macOS and Linux only)" >&2; exit 1 ;;
esac

case "$arch" in
  x86_64 | amd64) arch_part="x86_64" ;;
  arm64 | aarch64) arch_part="aarch64" ;;
  *) echo "kantui: unsupported architecture '$arch'" >&2; exit 1 ;;
esac

# Apple Silicon running a Rosetta shell still wants the native build.
if [ "$os" = "Darwin" ] && [ "$arch_part" = "x86_64" ] \
  && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
  arch_part="aarch64"
fi

target="${arch_part}-${os_part}"
asset="kantui-${target}.tar.gz"
url="https://github.com/${REPO}/releases/latest/download/${asset}"

if [ -n "${KANTUI_INSTALL_DIR:-}" ]; then
  dest="$KANTUI_INSTALL_DIR"
elif [ -w /usr/local/bin ]; then
  dest="/usr/local/bin"
else
  dest="$HOME/.local/bin"
fi

tmp=$(mktemp -d)
new="$dest/.kantui.new.$$"
trap 'rm -rf "$tmp" "$new"' EXIT
trap 'exit 1' INT TERM

mkdir -p "$dest"
if [ ! -w "$dest" ]; then
  echo "kantui: no permission to write to $dest, try again with sudo" >&2
  exit 1
fi

echo "kantui: downloading ${target} build"
curl -fsSL "$url" -o "$tmp/$asset"
curl -fsSL "$url.sha256" -o "$tmp/$asset.sha256"

expected=$(cut -d ' ' -f1 "$tmp/$asset.sha256")
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | cut -d ' ' -f1)
else
  actual=$(shasum -a 256 "$tmp/$asset" | cut -d ' ' -f1)
fi
if [ "$expected" != "$actual" ]; then
  echo "kantui: checksum mismatch, aborting" >&2
  exit 1
fi

tar -xzf "$tmp/$asset" -C "$tmp"
# Renamed into place, so a failed copy never leaves a broken kantui behind.
install -m 755 "$tmp/kantui" "$new"
mv -f "$new" "$dest/kantui"

echo "kantui: installed to $dest/kantui"
case ":$PATH:" in
  *":$dest:"*) ;;
  *) echo "kantui: add $dest to your PATH, e.g. export PATH=\"$dest:\$PATH\"" ;;
esac

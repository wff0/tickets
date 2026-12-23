#!/usr/bin/env bash
set -euo pipefail

install_linux_deps() {
  local base_pkgs=(
    libgtk-3-dev
    libappindicator3-dev
    librsvg2-dev
    patchelf
    libsoup2.4-dev
    pkg-config
  )

  if dpkg -s "${base_pkgs[@]}" libwebkit2gtk-4.0-dev >/dev/null 2>&1 \
    && pkg-config --exists webkit2gtk-4.0 javascriptcoregtk-4.0 gtk+-3.0 libsoup-2.4; then
    return 0
  fi

  sudo DEBIAN_FRONTEND=noninteractive apt-get update
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y "${base_pkgs[@]}"

  if dpkg -s libwebkit2gtk-4.0-dev >/dev/null 2>&1 \
    && pkg-config --exists webkit2gtk-4.0 javascriptcoregtk-4.0; then
    return 0
  fi

  if apt-cache show libwebkit2gtk-4.0-dev >/dev/null 2>&1; then
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y libwebkit2gtk-4.0-dev
    return 0
  fi

  # Ubuntu 24.04 dropped webkit2gtk-4.0; install Tauri 1 deps from jammy archives.
  local arch mirror tmp pkg rel
  arch="$(dpkg --print-architecture)"
  mirror="$(awk '/^URIs:/ {print $2; exit}' /etc/apt/sources.list.d/ubuntu.sources 2>/dev/null || true)"
  mirror="${mirror%/}"
  if [[ -z "$mirror" ]]; then
    if [[ "$arch" == "amd64" || "$arch" == "i386" ]]; then
      mirror="http://archive.ubuntu.com/ubuntu"
    else
      mirror="http://ports.ubuntu.com/ubuntu-ports"
    fi
  fi

  tmp="$(mktemp -d)"
  trap "rm -rf -- '$tmp'" EXIT

  curl -fsSL "$mirror/dists/jammy-updates/main/binary-${arch}/Packages.gz" | gzip -dc > "$tmp/jammy-updates.txt"
  curl -fsSL "$mirror/dists/jammy/main/binary-${arch}/Packages.gz" | gzip -dc > "$tmp/jammy.txt"

  for pkg in \
    libicu70 \
    libjavascriptcoregtk-4.0-18 \
    libjavascriptcoregtk-4.0-dev \
    libwebkit2gtk-4.0-37 \
    libwebkit2gtk-4.0-dev; do
    rel="$(awk -v p="$pkg" '
      $0 == "Package: " p { hit = 1; next }
      hit && /^Filename: / { f = $2 }
      hit && /^$/ { hit = 0 }
      END { print f }
    ' "$tmp/jammy-updates.txt")"
    if [[ -z "$rel" ]]; then
      rel="$(awk -v p="$pkg" '
        $0 == "Package: " p { hit = 1; next }
        hit && /^Filename: / { f = $2 }
        hit && /^$/ { hit = 0 }
        END { print f }
      ' "$tmp/jammy.txt")"
    fi
    if [[ -z "$rel" ]]; then
      echo "Could not locate $pkg for $arch in jammy archive" >&2
      return 1
    fi
    curl -fsSL "$mirror/$rel" -o "$tmp/$(basename "$rel")"
  done

  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y "$tmp"/*.deb
  rm -rf -- "$tmp"
  trap - EXIT
}

if command -v apt-get >/dev/null 2>&1; then
  install_linux_deps
fi

git config --global url."https://github.com/".insteadOf ssh://git@github.com/

yarn_lock_clean=0
if git rev-parse --is-inside-work-tree >/dev/null 2>&1 && git diff --quiet -- yarn.lock 2>/dev/null; then
  yarn_lock_clean=1
fi

npm_config_allow_git=all npm ci

if [[ "$yarn_lock_clean" -eq 1 ]]; then
  git checkout -- yarn.lock 2>/dev/null || true
fi

cargo fetch --locked --manifest-path src-tauri/Cargo.toml

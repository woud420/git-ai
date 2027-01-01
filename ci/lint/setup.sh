#!/usr/bin/env bash
set -euo pipefail

python3 ci/lint/pins.py

# Install only in this checkout. Each row pins the archive and its binary member.
platform=$(uname -s)-$(uname -m)
# The optional keyring build links D-Bus on Linux. Only provision hosted runners.
if [[ "$platform" == Linux-* && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]] &&
    ! pkg-config --exists dbus-1; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends pkg-config libdbus-1-dev
fi
dest=ci/lint/.tools
mkdir -p "$dest/bin"
archive=$(mktemp)
trap 'rm -f "$archive"' EXIT
found=false
while read -r target digest url member; do
  [[ "$target" == "$platform" ]] || continue
  found=true
  tool=${member##*/}
  echo "Installing $tool"
  curl -fsSL --retry 3 "$url" -o "$archive"
  printf '%s  %s\n' "$digest" "$archive" | shasum -a 256 -c -
  tar -xzOf "$archive" "$member" > "$dest/bin/$tool"
  chmod +x "$dest/bin/$tool"
done < ci/lint/tools.lock
if ! $found; then
  echo "No pinned binaries for $platform. Install the tools on PATH." >&2
  exit 1
fi

python3 -m venv "$dest"
"$dest/bin/python" -m pip install --disable-pip-version-check ruff==0.17.8 complexipy==7.0.0 mypy==2.5.0 \
  tree-sitter==0.25.2 tree-sitter-rust==0.24.2

npm ci --ignore-scripts --prefix agent-support/opencode
npm install --ignore-scripts --no-save --no-package-lock \
  eslint@10.17.0 typescript-eslint@8.79.0 typescript@6.0.3 \
  @eslint-community/eslint-plugin-eslint-comments@4.8.1 oxlint@1.100.0 @types/node@26.6.12 \
  @ampcode/plugin@0.0.0-20261229001235-ga67b769 @mariozechner/pi-coding-agent@0.73.1

bash ci/lint/capnp.sh "$PWD/$dest"

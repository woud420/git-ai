#!/usr/bin/env bash
set -euo pipefail

# Match the compiler used to generate the checked-in schema (schemas/README.md).
version=1.5.0
digest=77dbc13ca82d9c87ddb4581dd49559d45b63096433d3dadea08b7f31b360a5ba
prefix=$1/capnproto
export PATH="$prefix/bin:$PATH"
if [[ "$(capnp --version 2>/dev/null || true)" == "Cap'n Proto version $version" ]]; then
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
curl -fsSL --retry 3 "https://capnproto.org/capnproto-c++-$version.tar.gz" -o capnp.tgz
printf '%s  capnp.tgz\n' "$digest" | shasum -a 256 -c -
tar -xzf capnp.tgz
cd "capnproto-c++-$version"
./configure --prefix="$prefix" --disable-shared
make -j "$(getconf _NPROCESSORS_ONLN)"
make install

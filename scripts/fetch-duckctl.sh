#!/bin/sh
# Prints the path of a duckctl binary for one platform, fetching it first if needed.
#
#   scripts/fetch-duckctl.sh macosx_11_0_arm64
#   scripts/fetch-duckctl.sh manylinux_2_28_x86_64
#
# The duckctl the app ships with is the build `uvx duckctl` runs: the binary inside duckctl's PyPI
# wheel, at the version pinned below. Each wheel is checked against the sha256 PyPI publishes for
# it, and the binary is kept in target/ so a rebuild downloads nothing.
#
# A Linux wheel is repaired for portability: its binary is `duckctl.scripts/duckctl`, and it loads
# private copies of libudev and others from `$ORIGIN/../duckctl.libs`. That layout is kept, and the
# printed `duckctl` is a link to the binary, so copy the whole folder (`cp -a`), not the link alone.
set -eu

# Raise this to follow a robot release. Every package, macOS and Linux, takes it from here.
DUCKCTL_VERSION=0.24.0

platform=${1:?usage: fetch-duckctl.sh <wheel platform, e.g. macosx_11_0_arm64>}
cd "$(dirname "$0")/.."
cache=target/duckctl-$DUCKCTL_VERSION-$platform
if [ ! -x "$cache/duckctl" ] || [ ! -e "$cache/duckctl" ]; then
  rm -rf "$cache" && mkdir -p "$cache"
  found=$(curl -fsSL "https://pypi.org/pypi/duckctl/$DUCKCTL_VERSION/json" | python3 -I -c "
import json, sys
for f in json.load(sys.stdin)['urls']:
    if f['filename'].endswith('-$platform.whl'):
        print(f['url'], f['digests']['sha256'])
")
  [ -n "$found" ] || { echo "duckctl $DUCKCTL_VERSION has no $platform wheel on PyPI" >&2; exit 1; }
  url=${found% *}
  sha=${found#* }
  curl -fsSL "$url" -o "$cache/duckctl.whl"
  if command -v sha256sum >/dev/null; then
    echo "$sha  $cache/duckctl.whl" | sha256sum -c - >/dev/null
  else
    echo "$sha  $cache/duckctl.whl" | shasum -a 256 -c - >/dev/null
  fi
  if unzip -l "$cache/duckctl.whl" 'duckctl.scripts/duckctl' >/dev/null 2>&1; then
    unzip -q "$cache/duckctl.whl" 'duckctl.scripts/*' 'duckctl.libs/*' -d "$cache"
    chmod +x "$cache/duckctl.scripts/duckctl"
    ln -s duckctl.scripts/duckctl "$cache/duckctl"
  else
    unzip -p "$cache/duckctl.whl" "duckctl-$DUCKCTL_VERSION.data/scripts/duckctl" > "$cache/duckctl.tmp"
    chmod +x "$cache/duckctl.tmp"
    mv "$cache/duckctl.tmp" "$cache/duckctl"
  fi
  rm "$cache/duckctl.whl"
fi
echo "$cache/duckctl"

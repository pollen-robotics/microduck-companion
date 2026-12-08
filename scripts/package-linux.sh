#!/bin/sh
# Builds target/microduck-linux-<arch>.tar.gz: the tray app and, beside it, the duckctl it ships
# with (pinned in scripts/fetch-duckctl.sh), with the private libraries duckctl loads. The app
# looks for duckctl beside its own binary first, so they stay together wherever they are unpacked.
set -eu
cd "$(dirname "$0")/.."

case "$(uname -m)" in
  x86_64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) echo "no duckctl for $(uname -m)" >&2; exit 1 ;;
esac

cargo build --release
out=target/microduck-linux-$arch
rm -rf "$out" && mkdir -p "$out"
cp target/release/duck-companion "$out/"
duckctl=$(scripts/fetch-duckctl.sh "manylinux_2_28_$arch")
cp -a "$(dirname "$duckctl")/." "$out/"
tar -C target -czf "$out.tar.gz" "microduck-linux-$arch"
echo "built $out.tar.gz with duckctl $("$out/duckctl" --version | cut -d' ' -f2)"

#!/bin/sh
# Installs or updates the Microduck companion from the latest GitHub release: no Rust, no build.
#
#   curl -fsSL https://raw.githubusercontent.com/pollen-robotics/microduck-companion/main/install.sh | sh
#
# While the repository is private, GitHub serves neither this script nor the release to a bare
# curl. Then, with the GitHub CLI logged in (`gh auth login`):
#
#   gh api repos/pollen-robotics/microduck-companion/contents/install.sh -H 'Accept: application/vnd.github.raw' | sh
#
# It downloads with `gh` whenever curl is refused.
#
# macOS: Microduck.app into /Applications (~/Applications if that is not writable), then opens it.
# Linux: the app and its duckctl into ~/.local/share/microduck-companion, with `duck-companion` on
# PATH through ~/.local/bin.
set -eu

repo=pollen-robotics/microduck-companion
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# The latest release's asset: a plain download when the release is public, `gh` otherwise.
# MICRODUCK_FROM=<folder> takes it from that folder instead, for a package built locally.
fetch() {
  if [ -n "${MICRODUCK_FROM:-}" ]; then
    cp "$MICRODUCK_FROM/$1" "$tmp/$1" || die "no $1 in $MICRODUCK_FROM"
    return
  fi
  if curl -fsSL "https://github.com/$repo/releases/latest/download/$1" -o "$tmp/$1" 2>/dev/null; then
    return
  fi
  command -v gh >/dev/null 2>&1 ||
    die "could not download $1. The repository is private: install the GitHub CLI, run \`gh auth login\`, and try again."
  gh release download --repo "$repo" --pattern "$1" --dir "$tmp" ||
    die "could not download $1 with gh. Is \`gh auth login\` done, with access to $repo?"
}

case "$(uname -s)" in
Darwin)
  say "Downloading Microduck for macOS…"
  fetch Microduck-macos.zip
  ditto -x -k "$tmp/Microduck-macos.zip" "$tmp/app"
  dest=/Applications
  [ -w "$dest" ] || { dest=$HOME/Applications; mkdir -p "$dest"; }
  # The running copy, if any, is replaced: stop it first.
  pkill -x duck-companion 2>/dev/null && sleep 1 || true
  rm -rf "$dest/Microduck.app"
  ditto "$tmp/app/Microduck.app" "$dest/Microduck.app"
  # Downloaded by curl, so never quarantined; by gh, it might be. Either way, nothing to ask.
  xattr -dr com.apple.quarantine "$dest/Microduck.app" 2>/dev/null || true
  open "$dest/Microduck.app"
  say "Installed $dest/Microduck.app and started it: look for the duck in the menu bar."
  say "macOS asks for Bluetooth and Local Network the first time: allow both."
  say "To start it at login: System Settings → General → Login Items → add Microduck."
  ;;
Linux)
  case "$(uname -m)" in
    x86_64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "no Linux build for $(uname -m)" ;;
  esac
  say "Downloading Microduck for Linux ($arch)…"
  fetch "microduck-linux-$arch.tar.gz"
  tar -xzf "$tmp/microduck-linux-$arch.tar.gz" -C "$tmp"
  home=${XDG_DATA_HOME:-$HOME/.local/share}/microduck-companion
  pkill -x duck-companion 2>/dev/null && sleep 1 || true
  rm -rf "$home" && mkdir -p "$home" "$HOME/.local/bin"
  # The app, duckctl (a link to duckctl.scripts/duckctl) and the libraries duckctl loads.
  cp -a "$tmp/microduck-linux-$arch/." "$home/"
  # A link, so the app still finds the duckctl beside its real binary.
  ln -sf "$home/duck-companion" "$HOME/.local/bin/duck-companion"
  say "Installed $home, with duck-companion linked into ~/.local/bin."

  # What the tray needs at run time; the package names are Debian/Ubuntu's.
  missing=""
  for lib in libayatana-appindicator3.so.1:libayatana-appindicator3-1 libxdo.so.3:libxdo3 libgtk-3.so.0:libgtk-3-0; do
    ldconfig -p 2>/dev/null | grep -q "${lib%%:*}" || missing="$missing ${lib#*:}"
  done
  command -v zenity >/dev/null 2>&1 || missing="$missing zenity"
  command -v notify-send >/dev/null 2>&1 || missing="$missing libnotify-bin"
  if [ -n "$missing" ]; then
    say ""
    say "It also needs:$missing"
    say "  sudo apt install$missing"
  fi
  say ""
  say "Start it with: duck-companion &"
  ;;
*)
  die "Microduck runs on macOS and Linux, not $(uname -s)."
  ;;
esac

#!/bin/sh
# Install zl-app for the current user: binary link, icon, .desktop entry.
# Usage: crates/zl-app/install-local.sh [debug|release]   (default: release if built, else debug)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
profile=${1:-}
if [ -z "$profile" ]; then
  if [ -x "$root/target/release/zl-app" ]; then profile=release; else profile=debug; fi
fi
bin="$root/target/$profile/zl-app"
[ -x "$bin" ] || { echo "chưa build: $bin" >&2; exit 1; }
data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$HOME/.local/bin" "$data/applications" "$data/icons/hicolor/scalable/apps"
ln -sf "$bin" "$HOME/.local/bin/zl-app"
install -m 644 "$here/data/dev.zlsv.ZlApp.svg" "$data/icons/hicolor/scalable/apps/"
sed "s|^Exec=.*|Exec=$HOME/.local/bin/zl-app|" "$here/data/dev.zlsv.ZlApp.desktop" > "$data/applications/dev.zlsv.ZlApp.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$data/icons/hicolor" || true
echo "đã cài: $profile → ~/.local/bin/zl-app"

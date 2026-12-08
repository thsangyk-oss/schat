#!/bin/sh
# Build the Windows app and package it: dist/zl-sv.msi (per-user installer) and
# dist/zl-sv-windows.zip (exe + install.ps1). Needs mingw-w64 and wixl (apt install wixl).
set -eu
cd "$(dirname "$0")/../.."
# Private settings (not committed), e.g. ZL_DEFAULT_SERVER=http://my-server.my-tailnet.ts.net
[ -f local.env ] && . ./local.env && export ZL_DEFAULT_SERVER
export PATH="$HOME/.cargo/bin:$PATH"
# Build number = minutes since 2026-01-01 UTC, like the APK's version code; the app compares it
# with the server's for auto-update. MSI versions are major.minor.build (minor < 256,
# build < 65536): 0.<build / 65536>.<build % 65536>.
ZL_BUILD=${ZL_BUILD:-$(( ($(date +%s) - 1767225600) / 60 ))}
VERSION="0.$((ZL_BUILD / 65536)).$((ZL_BUILD % 65536))"
export ZL_BUILD ZL_BUILD_VERSION="$VERSION"
nice cargo build --release --target x86_64-pc-windows-gnu -p zl-app
cp target/x86_64-pc-windows-gnu/release/zl-app.exe dist/windows/zl-app.exe
ico=$(ls -t target/x86_64-pc-windows-gnu/release/build/zl-app-*/out/zl-sv.ico target/x86_64-pc-windows-gnu/release/build/zl-app/*/out/zl-sv.ico 2>/dev/null | head -n1)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sed -e "s|@VERSION@|$VERSION|g" -e "s|@EXE@|$PWD/dist/windows/zl-app.exe|g" -e "s|@ICO@|$PWD/$ico|g" tools/windows/zl-sv.wxs > "$work/zl-sv.wxs"
wixl -a x64 -o dist/zl-sv.msi "$work/zl-sv.wxs"
python3 - <<'PY'
import zipfile
with zipfile.ZipFile('dist/zl-sv-windows.zip', 'w', zipfile.ZIP_DEFLATED) as z:
    for f in ['zl-app.exe', 'install.ps1']:
        z.write('dist/windows/' + f, f)
PY
echo "$ZL_BUILD" > dist/windows/build.txt
echo "zl-sv build $ZL_BUILD ($VERSION): dist/zl-sv.msi, dist/zl-sv-windows.zip"

#!/bin/sh
# Build zl-app for Android and package a signed APK.
#   tools/android/build-apk.sh [release|debug] [aarch64|x86_64]
# aarch64: phones (default). x86_64: the emulator on an x86_64 dev machine.
# Needs: rustup target <arch>-linux-android, a clang (system or ~/Android/android-ndk-*), java,
#   and the pieces fetched by: python3 tools/android/fetch-sdk.py .android-sdk
# Output: target/zl-sv.apk (aarch64) or target/zl-sv-x86_64.apk
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
# Private settings (not committed), e.g. ZL_DEFAULT_SERVER=http://my-server.my-tailnet.ts.net
[ -f local.env ] && . ./local.env && export ZL_DEFAULT_SERVER
profile=${1:-release}
arch=${2:-aarch64}
sdk=$root/.android-sdk
key=${ZL_APK_KEY:-$HOME/.config/zl-sv/android-signing.pem}
export PATH="$HOME/.cargo/bin:$PATH"

[ -f "$sdk/android.jar" ] || { echo "thiếu $sdk — chạy: python3 tools/android/fetch-sdk.py .android-sdk" >&2; exit 1; }
[ -f "$key" ] || { echo "thiếu khóa ký $key" >&2; exit 1; }

case "$arch" in
  aarch64) cc="$root/tools/android/clang-android.sh"; out=target/zl-sv.apk ;;
  x86_64) cc="$root/tools/android/clang-android-x86_64.sh"; out=target/zl-sv-x86_64.apk ;;
  *) echo "kiến trúc không hỗ trợ: $arch" >&2; exit 1 ;;
esac
triple=$arch-linux-android
envtriple=$(echo "$triple" | tr - _)
export "CC_$envtriple=$cc" "CXX_$envtriple=$cc" "AR_$envtriple=ar"
# Slint's Java helper needs API ≥ 34 to compile; the `apk` crate can only read API 33's resource
# table, so packaging below keeps using $sdk/android.jar.
compile_jar=$sdk/android.jar
for p in "$HOME"/Android/sdk/platforms/android-3[4-9]/android.jar; do [ -f "$p" ] && compile_jar=$p; done
export ANDROID_JAR="$compile_jar"
export ANDROID_D8_JAR="$sdk/d8.jar"

flag=""; [ "$profile" = release ] && flag="--release"
# Build number = version code (minutes since 2026-01-01 UTC); the app compares it with the
# server's for auto-update.
code=${ZL_BUILD:-$(( ($(date +%s) - 1767225600) / 60 ))}
export ZL_BUILD="$code"
nice cargo build $flag --target "$triple" -p zl-app --lib
nice cargo build -p zl-apk

lib=target/$triple/$profile/libzl_app.so
libs="--lib $lib"
# Ship libc++_shared.so only if something links against it.
if readelf -d "$lib" | grep -q 'libc++_shared.so'; then
  libs="$libs --lib $sdk/sysroot/usr/lib/$triple/libc++_shared.so"
fi
# Version code = build number (above), so every build installs over the previous one.
# Java part: the KeepAlive foreground service (stay connected in the background).
jwork=$(mktemp -d)
javac --release 8 -nowarn -cp "$sdk/android.jar" -d "$jwork/classes" tools/android/java/dev/zlsv/*.java 2>&1 | grep -v "warning" || true
mkdir -p "$jwork/dex"
java -cp "$sdk/d8.jar" com.android.tools.r8.D8 --release --min-api 28 --lib "$sdk/android.jar" --output "$jwork/dex" $(find "$jwork/classes" -name '*.class')
target/debug/zl-apk --dex "$jwork/dex/classes.dex" $libs --arch "$arch" --android-jar "$sdk/android.jar" --icon crates/zl-app/data/brand/schat-512.png \
  --key "$key" --version-code "$code" --version-name "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)" \
  --out "$out"
rm -rf "$jwork"
echo "$code" > "${out%.apk}.build"

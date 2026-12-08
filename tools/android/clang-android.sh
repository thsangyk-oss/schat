#!/bin/sh
# Cross C compiler / linker for Android: a clang (system, or the NDK's when there is none) +
# rust-lld + the NDK r30 sysroot fetched by fetch-sdk.py. The prebuilt Skia needs r30's libc++,
# so the sysroot must be r30 even when the clang binary comes from an older NDK.
# Target arch: from the script name (clang-android-x86_64.sh → x86_64), else aarch64.
here=$(cd "$(dirname "$0")" && pwd)
sdk=${ZL_ANDROID_SDK:-$here/../../.android-sdk}
api=${ZL_ANDROID_API:-28}
case "$(basename "$0")" in
  *x86_64*) arch=x86_64 ;;
  *) arch=aarch64 ;;
esac
clang=${ZL_CLANG:-}
if [ -z "$clang" ]; then
  if command -v clang >/dev/null 2>&1; then
    clang=clang
  else
    clang=$(ls -d "$HOME"/Android/android-ndk-*/toolchains/llvm/prebuilt/linux-x86_64/bin/clang 2>/dev/null | tail -n1)
  fi
fi
[ -n "$clang" ] || { echo "clang-android: không tìm thấy clang (cài clang hoặc NDK vào ~/Android)" >&2; exit 1; }
# Fake clang resource dir: the clang's own headers + the NDK r30 runtime libs.
res=$sdk/clang-resource
if [ ! -d "$res/lib/linux" ] || [ "$(readlink "$res/include")" != "$("$clang" -print-resource-dir)/include" ]; then
  mkdir -p "$res/lib"
  ln -sfn "$("$clang" -print-resource-dir)/include" "$res/include"
  ln -sfn ../../clang-rt "$res/lib/linux"
fi
# Alpine patches its clang to always add -lssp_nonshared; satisfy it with an empty archive.
[ -f "$sdk/clang-rt/$arch/libssp_nonshared.a" ] || ar rc "$sdk/clang-rt/$arch/libssp_nonshared.a" 2>/dev/null || true
# Shared libraries must not keep unresolved (non-weak) symbols: Android fails to load them at
# runtime ("cannot locate symbol") and the app just closes. Fail at link time instead.
defs=""
for a in "$@"; do [ "$a" = "-shared" ] && defs="-Wl,-z,defs"; done
# cc-rs passes an unversioned --target, which the r30 headers reject: add the API level.
for a in "$@"; do
  shift
  case "$a" in
    --target=*-linux-android) a="$a$api" ;;
  esac
  set -- "$@" "$a"
done
lld=$(ls -d "$HOME"/.rustup/toolchains/*/lib/rustlib/*/bin/gcc-ld/ld.lld 2>/dev/null | head -n1)
exec "$clang" --no-default-config --target="$arch"-linux-android"$api" --sysroot="$sdk/sysroot" -resource-dir="$res" \
  ${lld:+--ld-path="$lld"} -fuse-ld=lld -L"$sdk/clang-rt/$arch" \
  -Wl,-z,max-page-size=16384 $defs "$@"

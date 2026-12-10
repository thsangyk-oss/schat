#!/bin/sh
# Offer the builds in dist/ to the apps as an update (they check the server every 30 minutes
# and on connect; the user taps "Cập nhật"). Copies into the server's data folder; no restart.
#   tools/publish-update.sh [all|windows|android] ["ghi chú hiện cho người dùng"]
# Windows: dist/zl-sv.msi + dist/windows/build.txt (tools/windows/build-msi.sh).
# Android: dist/android/zl-sv.apk + dist/android/build.txt (tools/android/build-apk.sh, then copy).
set -eu
cd "$(dirname "$0")/.."
which=${1:-all}
notes=${2:-}
data=${ZL_DATA:-$HOME/.local/share/zl-sv}

publish() {
  platform=$1 src=$2 buildfile=$3 name=$4
  [ -f "$src" ] && [ -f "$buildfile" ] || { echo "bỏ qua $platform: thiếu $src hoặc $buildfile" >&2; return 0; }
  build=$(tr -dc 0-9 < "$buildfile")
  dir="$data/updates/$platform"
  mkdir -p "$dir"
  chmod 700 "$data/updates" "$dir"
  cp "$src" "$dir/$name.part"
  # Keep a copy per build: an app that saw the previous latest.json still gets the file it
  # expects (/api/update/<platform>?build=N); keep the last 3.
  cp "$dir/$name.part" "$dir/$build-$name"
  ls -1t "$dir" | grep -E "^[0-9]+-$name\$" | tail -n +4 | while read -r old; do rm -f "$dir/$old"; done
  mv "$dir/$name.part" "$dir/$name"
  ZL_P="$platform" ZL_B="$build" ZL_F="$name" ZL_N="$notes" ZL_D="$dir" python3 - <<'PY'
import hashlib, json, os
d, f, b = os.environ["ZL_D"], os.environ["ZL_F"], int(os.environ["ZL_B"])
data = open(os.path.join(d, f), "rb").read()
m = {"build": b, "version": f"0.{b // 65536}.{b % 65536}", "file": f, "size": len(data),
     "sha256": hashlib.sha256(data).hexdigest(), "notes": os.environ["ZL_N"]}
tmp = os.path.join(d, "latest.json.part")
with open(tmp, "w") as out:
    json.dump(m, out, ensure_ascii=False, indent=1)
os.replace(tmp, os.path.join(d, "latest.json"))
print(f'{os.environ["ZL_P"]}: build {b} ({m["version"]}), {len(data) / 1048576:.1f} MB')
PY
}

# Windows exe patches: keep the last few exes (zstd-compressed) and make a zstd --patch-from patch
# from each to the newest exe, so an app on one of those builds downloads a few MB instead of
# the MSI (src/update.rs). Listed in latest.json (exe_sha256, exe_size, patches).
patches() {
  dir="$data/updates/windows" exe=dist/windows/zl-app.exe
  [ -f "$exe" ] && [ -f "$dir/latest.json" ] || return 0
  build=$(tr -dc 0-9 < dist/windows/build.txt)
  mkdir -p "$dir/exe"
  chmod 700 "$dir/exe"
  zstd -q -f -3 --long=27 "$exe" -o "$dir/exe/$build.exe.zst"
  ls -1 "$dir/exe" | grep -E '^[0-9]+\.exe\.zst$' | sort -n | head -n -6 | while read -r old; do rm -f "$dir/exe/$old"; done
  rm -f "$dir"/patch-*.zst
  tmp=$(mktemp -d)
  for z in "$dir"/exe/*.exe.zst; do
    old=$(basename "$z" .exe.zst)
    [ "$old" = "$build" ] && continue
    zstd -q -d -f --long=27 "$z" -o "$tmp/old.exe"
    zstd -q -f -12 --long=27 --patch-from="$tmp/old.exe" "$exe" -o "$dir/patch-$old-$build.zst"
  done
  rm -rf "$tmp"
  ZL_D="$dir" ZL_B="$build" ZL_E="$exe" python3 - <<'PY'
import glob, hashlib, json, os
d, b = os.environ["ZL_D"], os.environ["ZL_B"]
exe = open(os.environ["ZL_E"], "rb").read()
m = json.load(open(os.path.join(d, "latest.json")))
if str(m.get("build")) != b:
    raise SystemExit("latest.json không phải build " + b)
m["exe_sha256"] = hashlib.sha256(exe).hexdigest()
m["exe_size"] = len(exe)
m["patches"] = {}
for p in sorted(glob.glob(os.path.join(d, f"patch-*-{b}.zst"))):
    old = os.path.basename(p).split("-")[1]
    m["patches"][old] = os.path.basename(p)
    print(f"  bản vá từ {old}: {os.path.getsize(p) / 1048576:.1f} MB")
tmp = os.path.join(d, "latest.json.part")
json.dump(m, open(tmp, "w"), ensure_ascii=False, indent=1)
os.replace(tmp, os.path.join(d, "latest.json"))
PY
}

case "$which" in all|windows) publish windows dist/zl-sv.msi dist/windows/build.txt zl-sv.msi; patches ;; esac
case "$which" in all|android) publish android dist/android/zl-sv.apk dist/android/build.txt zl-sv.apk ;; esac

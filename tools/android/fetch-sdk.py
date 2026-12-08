#!/usr/bin/env python3
"""Fetch only the platform-independent pieces of the Android NDK/SDK needed to build zl-app.

Google ships NDK/build-tools binaries for x86_64 hosts only. On an aarch64 host we use the
system clang + rust-lld, so all we need are files that do not depend on the host:
  * NDK sysroot headers + aarch64 libs (one API level) and the aarch64 clang runtime,
  * android.jar (platform), d8.jar (build-tools; Java).
Files are pulled out of the remote zips with HTTP range requests (~tens of MB, not ~800 MB).

Usage: fetch-sdk.py <dest-dir>
"""
import io, os, struct, sys, urllib.request, zipfile, zlib

BASE = "https://dl.google.com/android/repository/"
# Must be at least as new as the NDK skia-binaries were built with (libc++ ABI, e.g. __hash_memory).
NDK = "android-ndk-r30-linux.zip"
# API 33: the `apk` crate (manifest compiler) cannot parse API 35's resource table.
PLATFORM = "platform-33_r02.zip"
BUILD_TOOLS = "build-tools_r35_linux.zip"
API = "28"
# aarch64: phones; x86_64: the emulator on an x86_64 dev machine.
ARCHES = ("aarch64", "x86_64")


class HttpFile(io.RawIOBase):
    def __init__(self, url):
        self.url, self.pos = url, 0
        req = urllib.request.Request(url, method="HEAD")
        with urllib.request.urlopen(req) as r:
            self.size = int(r.headers["Content-Length"])
        self.fetched = 0

    def readable(self): return True
    def seekable(self): return True
    def tell(self): return self.pos

    def seek(self, off, whence=0):
        self.pos = {0: off, 1: self.pos + off, 2: self.size + off}[whence]
        return self.pos

    def range(self, start, end):  # inclusive end
        req = urllib.request.Request(self.url, headers={"Range": f"bytes={start}-{end}"})
        with urllib.request.urlopen(req) as r:
            data = r.read()
        self.fetched += len(data)
        return data

    def readinto(self, b):
        if self.pos >= self.size:
            return 0
        n = min(len(b), self.size - self.pos)
        data = self.range(self.pos, self.pos + n - 1)
        b[: len(data)] = data
        self.pos += len(data)
        return len(data)


def extract(name, want, dest, rename=lambda p: p):
    raw = HttpFile(BASE + name)
    zf = zipfile.ZipFile(io.BufferedReader(raw, buffer_size=1 << 20))
    infos = sorted((i for i in zf.infolist() if not i.is_dir() and want(i.filename)), key=lambda i: i.header_offset)
    total = sum(i.compress_size for i in infos)
    print(f"{name}: {len(infos)} files, {total / 1e6:.1f} MB compressed", flush=True)
    # Coalesce neighbouring members into large range requests.
    i = 0
    while i < len(infos):
        j, start = i, infos[i].header_offset
        end = start
        while j < len(infos) and infos[j].header_offset - end < (256 << 10) and end - start < (32 << 20):
            end = infos[j].header_offset + 30 + len(infos[j].filename.encode()) + 1024 + infos[j].compress_size
            j += 1
        blob = raw.range(start, min(end, raw.size) - 1)
        for info in infos[i:j]:
            o = info.header_offset - start
            sig, *_r, nlen, xlen = struct.unpack("<IHHHHHIIIHH", blob[o:o + 30])
            assert sig == 0x04034B50, info.filename
            o += 30 + nlen + xlen
            if o + info.compress_size > len(blob):  # extra field larger than guessed
                data = raw.range(info.header_offset + 30 + nlen + xlen, info.header_offset + 30 + nlen + xlen + info.compress_size - 1)
            else:
                data = blob[o:o + info.compress_size]
            if info.compress_type == zipfile.ZIP_DEFLATED:
                data = zlib.decompress(data, -15)
            assert zlib.crc32(data) == info.CRC, info.filename
            out = os.path.join(dest, rename(info.filename))
            os.makedirs(os.path.dirname(out), exist_ok=True)
            with open(out, "wb") as f:
                f.write(data)
        i = j
    print(f"  downloaded {raw.fetched / 1e6:.1f} MB", flush=True)


def main():
    dest = os.path.abspath(sys.argv[1])
    os.makedirs(dest, exist_ok=True)
    top = NDK.rsplit("-linux", 1)[0]
    sysroot = top + "/toolchains/llvm/prebuilt/linux-x86_64/sysroot/"
    clang = top + "/toolchains/llvm/prebuilt/linux-x86_64/lib/clang/"

    def ndk_want(p):
        if p.startswith(sysroot + "usr/include/"):
            return True
        for arch in ARCHES:
            lib = sysroot + f"usr/lib/{arch}-linux-android/"
            if p.startswith(lib):
                rest = p[len(lib):]
                return "/" not in rest or rest.startswith(API + "/")
        return p.startswith(clang) and any(a in p for a in ARCHES) and "/lib/linux/" in p

    def ndk_rename(p):
        if p.startswith(sysroot):
            return "sysroot/" + p[len(sysroot):]
        # .../lib/clang/18/lib/linux/<file> -> clang-rt/<file>
        return "clang-rt/" + p.split("/lib/linux/", 1)[1]

    only = set(sys.argv[2:])  # optional: ndk platform build-tools
    if not only or "ndk" in only:
        extract(NDK, ndk_want, dest, ndk_rename)
    if only and "platform" not in only:
        return
    extract(PLATFORM, lambda p: p.endswith("/android.jar"), dest, lambda p: "android.jar")
    extract(BUILD_TOOLS, lambda p: p.endswith("/lib/d8.jar"), dest, lambda p: "d8.jar")
    with open(os.path.join(dest, "VERSIONS"), "w") as f:
        f.write(f"{NDK} api={API}\n{PLATFORM}\n{BUILD_TOOLS}\n")


if __name__ == "__main__":
    main()

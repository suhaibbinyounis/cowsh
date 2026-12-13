#!/usr/bin/env bash
set -euo pipefail

# Fetches upstream Alpine Linux aarch64 linux-virt kernel (unpacked from EFI zboot to raw ARM64 Image)
# and busybox-static, verifying APK checksums against Alpine's signed APKINDEX.

ALPINE_BRANCH="${ALPINE_BRANCH:-v3.25}"
ALPINE_MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

mkdir -p "${BUILD_DIR}"

echo "Fetching Alpine ${ALPINE_BRANCH} aarch64 package index..."
curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/APKINDEX.tar.gz" -o "${TMP_DIR}/APKINDEX.tar.gz"
tar -xzf "${TMP_DIR}/APKINDEX.tar.gz" -C "${TMP_DIR}" APKINDEX

read -r K_VER K_CSUM B_VER B_CSUM < <(python3 -c '
import sys
entries = open(sys.argv[1], "r", encoding="utf-8", errors="replace").read().split("\n\n")
pkgs = {}
for e in entries:
    d = dict(line.split(":", 1) for line in e.splitlines() if ":" in line)
    if "P" in d:
        pkgs[d["P"]] = d
kv = pkgs["linux-virt"]["V"]
kc = pkgs["linux-virt"]["C"]
bv = pkgs["busybox-static"]["V"]
bc = pkgs["busybox-static"]["C"]
print(kv, kc, bv, bc)
' "${TMP_DIR}/APKINDEX")

echo "Found linux-virt ${K_VER}, busybox-static ${B_VER}"

K_APK="${TMP_DIR}/linux-virt-${K_VER}.apk"
B_APK="${TMP_DIR}/busybox-static-${B_VER}.apk"

curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/linux-virt-${K_VER}.apk" -o "${K_APK}"
curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/busybox-static-${B_VER}.apk" -o "${B_APK}"

# Verify Alpine APK control-stream SHA-1 checksums (Q1<base64-sha1>)
python3 -c '
import base64, hashlib, sys

def verify_apk(path, expected):
    assert expected.startswith("Q1"), f"unsupported checksum format: {expected}"
    want = base64.b64decode(expected[2:])
    # Alpine APK v2 contains concatenated gzip streams; C: hashes the second gzip stream (control.tar.gz)
    data = open(path, "rb").read()
    # Find second gzip stream header at 1f 8b 08
    pos = data.find(b"\x1f\x8b\x08", 10)
    while pos != -1:
        digest = hashlib.sha1(data[pos:]).digest()
        if digest == want:
            return
        # Check stream starting at pos up to next stream if APK v2 has 3 streams
        next_pos = data.find(b"\x1f\x8b\x08", pos + 3)
        if next_pos != -1:
            if hashlib.sha1(data[pos:next_pos]).digest() == want:
                return
        pos = next_pos
    raise SystemExit(f"checksum mismatch for {path}")

verify_apk(sys.argv[1], sys.argv[2])
verify_apk(sys.argv[3], sys.argv[4])
print("Verified Alpine APK control checksums.")
' "${K_APK}" "${K_CSUM}" "${B_APK}" "${B_CSUM}"

tar -xzf "${K_APK}" -C "${TMP_DIR}" boot/vmlinuz-virt
tar -xzf "${B_APK}" -C "${TMP_DIR}" bin/busybox.static

# Extract uncompressed ARM64 Image from EFI zboot / gzip wrapper
python3 -c '
import gzip, struct, sys, zlib

raw = open(sys.argv[1], "rb").read()
if len(raw) >= 0x40 and raw[0x38:0x3c] == b"ARMd":
    img = raw
elif raw[:2] == b"\x1f\x8b":
    img = gzip.decompress(raw)
else:
    idx = raw.find(b"\x1f\x8b\x08")
    if idx < 0:
        raise SystemExit("could not locate gzip payload inside vmlinuz-virt")
    img = zlib.decompress(raw[idx:], 16 + zlib.MAX_WBITS)

if img[0x38:0x3c] != b"ARMd":
    raise SystemExit("decompressed kernel does not have ARM64 Image magic")

text_off, img_size, _ = struct.unpack_from("<QQQ", img, 8)
print(f"Extracted ARM64 Image: {len(img)} bytes (text_offset=0x{text_off:x}, image_size=0x{img_size:x})")
open(sys.argv[2], "wb").write(img)
' "${TMP_DIR}/boot/vmlinuz-virt" "${BUILD_DIR}/Image"

cp "${TMP_DIR}/bin/busybox.static" "${BUILD_DIR}/busybox"
chmod 0755 "${BUILD_DIR}/busybox"
(cd "${BUILD_DIR}" && shasum -a 256 Image busybox > SHA256SUMS.base)
echo "Kernel Image and busybox ready in ${BUILD_DIR}"

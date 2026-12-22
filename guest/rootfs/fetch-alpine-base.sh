#!/usr/bin/env bash
set -euo pipefail

# Fetches upstream Alpine Linux aarch64 linux-virt kernel (unpacked from EFI zboot to raw ARM64 Image)
# and busybox-static, verifying APK checksums against Alpine's signed APKINDEX.

ALPINE_BRANCH="${ALPINE_BRANCH:-v3.25}"
ALPINE_MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"
if [[ "${ALPINE_MIRROR}" != https://* ]]; then
    echo "error: ALPINE_MIRROR must use https:// (got ${ALPINE_MIRROR})" >&2
    exit 1
fi
if [[ ! "${ALPINE_BRANCH}" =~ ^[0-9A-Za-z._-]+$ ]]; then
    echo "error: invalid ALPINE_BRANCH '${ALPINE_BRANCH}'" >&2
    exit 1
fi
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

mkdir -p "${BUILD_DIR}"

echo "Fetching Alpine ${ALPINE_BRANCH} aarch64 package index..."
APKINDEX_GZ="${TMP_DIR}/APKINDEX.tar.gz"
curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/APKINDEX.tar.gz" -o "${APKINDEX_GZ}"

# Split concatenated gzip streams cleanly with bounded decompression, optionally verifying
# the APKINDEX RSA signature when ALPINE_PUBKEY is provided.
python3 - "${APKINDEX_GZ}" "${TMP_DIR}/APKINDEX" "${TMP_DIR}/apkindex.sig" "${TMP_DIR}/apkindex.data.gz" << 'PYEOF'
import io, sys, tarfile, zlib

MAX_INDEX_DECOMP = 64 * 1024 * 1024

def split_gzip_streams(data, max_bytes):
    streams = []
    offset = 0
    total = 0
    while offset < len(data):
        d = zlib.decompressobj(16 + zlib.MAX_WBITS)
        budget = max_bytes - total
        if budget <= 0:
            raise SystemExit("APKINDEX decompression size limit exceeded")
        out = d.decompress(data[offset:], budget)
        if d.unconsumed_tail:
            raise SystemExit("APKINDEX decompression size limit exceeded")
        out += d.flush()
        total += len(out)
        if total > max_bytes:
            raise SystemExit("APKINDEX decompression size limit exceeded")
        end = len(data) - len(d.unused_data)
        if end <= offset:
            raise SystemExit("malformed APKINDEX gzip stream")
        streams.append((data[offset:end], out))
        offset = end
    return streams

raw = open(sys.argv[1], "rb").read()
streams = split_gzip_streams(raw, MAX_INDEX_DECOMP)
if not streams:
    raise SystemExit("empty APKINDEX.tar.gz")

sig_bytes = None
data_raw = None
data_tar = None
if len(streams) >= 2:
    sig_raw, sig_tar = streams[0]
    with tarfile.open(fileobj=io.BytesIO(sig_tar), mode="r:") as tf:
        for m in tf.getmembers():
            if m.name.startswith(".SIGN.RSA.") and m.isfile():
                sig_bytes = tf.extractfile(m).read()
                break
    data_raw, data_tar = streams[1]
else:
    data_raw, data_tar = streams[0]

apkindex_content = None
with tarfile.open(fileobj=io.BytesIO(data_tar), mode="r:") as tf:
    for m in tf.getmembers():
        if m.name == "APKINDEX" and m.isfile():
            apkindex_content = tf.extractfile(m).read()
            break
if apkindex_content is None:
    raise SystemExit("APKINDEX missing from APKINDEX.tar.gz")
open(sys.argv[2], "wb").write(apkindex_content)
if sig_bytes is not None:
    open(sys.argv[3], "wb").write(sig_bytes)
open(sys.argv[4], "wb").write(data_raw)
PYEOF

if [[ -n "${ALPINE_PUBKEY:-}" ]]; then
    if [[ ! -f "${ALPINE_PUBKEY}" ]]; then
        echo "error: ALPINE_PUBKEY file not found: ${ALPINE_PUBKEY}" >&2
        exit 1
    fi
    if [[ ! -f "${TMP_DIR}/apkindex.sig" ]]; then
        echo "error: APKINDEX.tar.gz did not contain a .SIGN.RSA.* signature stream" >&2
        exit 1
    fi
    if ! command -v openssl >/dev/null 2>&1; then
        echo "error: openssl is required to verify ALPINE_PUBKEY signature" >&2
        exit 1
    fi
    openssl dgst -sha1 -verify "${ALPINE_PUBKEY}" -signature "${TMP_DIR}/apkindex.sig" "${TMP_DIR}/apkindex.data.gz" >/dev/null
    echo "Verified APKINDEX RSA signature."
else
    echo "warning: ALPINE_PUBKEY not set; skipping APKINDEX RSA signature check (set ALPINE_PUBKEY to pin Alpine release key)." >&2
fi

read -r K_VER K_CSUM B_VER B_CSUM < <(python3 -c '
import re, sys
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
ver_re = re.compile(r"^[0-9A-Za-z._-]+$")
if not ver_re.match(kv) or not ver_re.match(bv):
    raise SystemExit(f"invalid package version in APKINDEX: {kv!r} {bv!r}")
print(kv, kc, bv, bc)
' "${TMP_DIR}/APKINDEX")

if [[ ! "${K_VER}" =~ ^[0-9A-Za-z._-]+$ || ! "${B_VER}" =~ ^[0-9A-Za-z._-]+$ ]]; then
    echo "error: invalid package version string from APKINDEX" >&2
    exit 1
fi

echo "Found linux-virt ${K_VER}, busybox-static ${B_VER}"

K_APK="${TMP_DIR}/linux-virt-${K_VER}.apk"
B_APK="${TMP_DIR}/busybox-static-${B_VER}.apk"

curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/linux-virt-${K_VER}.apk" -o "${K_APK}"
curl -fSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/aarch64/busybox-static-${B_VER}.apk" -o "${B_APK}"

# Parse concatenated gzip streams cleanly, verify BOTH APK control SHA-1 checksum (Q1...) AND
# .PKGINFO datahash (SHA-256 of data.tar.gz), then extract requested regular files safely.
python3 - "${K_APK}" "${K_CSUM}" "boot/vmlinuz-virt" "${TMP_DIR}/vmlinuz-virt" "${B_APK}" "${B_CSUM}" "bin/busybox.static" "${TMP_DIR}/busybox.static" << 'PYEOF'
import base64, hashlib, io, re, sys, tarfile, zlib

MAX_APK_DECOMP = 256 * 1024 * 1024
HEX64 = re.compile(r"^[0-9a-f]{64}$")

def split_gzip_streams(data, max_bytes):
    streams = []
    offset = 0
    total = 0
    while offset < len(data):
        d = zlib.decompressobj(16 + zlib.MAX_WBITS)
        budget = max_bytes - total
        if budget <= 0:
            raise SystemExit("APK decompression size limit exceeded")
        out = d.decompress(data[offset:], budget)
        if d.unconsumed_tail:
            raise SystemExit("APK decompression size limit exceeded")
        out += d.flush()
        total += len(out)
        if total > max_bytes:
            raise SystemExit("APK decompression size limit exceeded")
        end = len(data) - len(d.unused_data)
        if end <= offset:
            raise SystemExit("malformed gzip stream in APK")
        streams.append((data[offset:end], out))
        offset = end
    return streams

def verify_and_extract(apk_path, expected_csum, target_member, out_path):
    if not expected_csum.startswith("Q1"):
        raise SystemExit(f"unsupported checksum format: {expected_csum}")
    want = base64.b64decode(expected_csum[2:], validate=True)
    if len(want) != 20:
        raise SystemExit(f"invalid SHA-1 checksum length ({len(want)} bytes) for {apk_path}")

    streams = split_gzip_streams(open(apk_path, "rb").read(), MAX_APK_DECOMP)
    if len(streams) < 2:
        raise SystemExit(f"APK {apk_path} has fewer than 2 gzip streams")

    # APK v2 layout: [signature?, control, data]
    ctrl_idx = len(streams) - 2
    data_idx = len(streams) - 1
    ctrl_raw, ctrl_tar = streams[ctrl_idx]
    data_raw, data_tar = streams[data_idx]

    if hashlib.sha1(ctrl_raw).digest() != want:
        raise SystemExit(f"APK control-stream SHA-1 mismatch for {apk_path}")

    pkginfo_text = None
    with tarfile.open(fileobj=io.BytesIO(ctrl_tar), mode="r:") as tf:
        for m in tf.getmembers():
            if m.name == ".PKGINFO" and m.isfile():
                pkginfo_text = tf.extractfile(m).read().decode("utf-8", errors="strict")
                break
    if pkginfo_text is None:
        raise SystemExit(f".PKGINFO missing in {apk_path}")

    datahash = None
    for line in pkginfo_text.splitlines():
        if line.startswith("datahash"):
            parts = line.split("=", 1)
            if len(parts) == 2 and parts[0].strip() == "datahash":
                datahash = parts[1].strip().lower()
                break
    if not datahash or not HEX64.match(datahash):
        raise SystemExit(f"missing or invalid .PKGINFO datahash in {apk_path}")
    actual_datahash = hashlib.sha256(data_raw).hexdigest()
    if actual_datahash != datahash:
        raise SystemExit(
            f"APK data-stream SHA-256 mismatch for {apk_path} "
            f"(got {actual_datahash}, expected {datahash})"
        )

    with tarfile.open(fileobj=io.BytesIO(data_tar), mode="r:") as tf:
        for m in tf.getmembers():
            if m.name == target_member and m.isfile():
                content = tf.extractfile(m).read()
                open(out_path, "wb").write(content)
                return
    raise SystemExit(f"member {target_member} not found in {apk_path}")

verify_and_extract(sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4])
verify_and_extract(sys.argv[5], sys.argv[6], sys.argv[7], sys.argv[8])
print("Verified Alpine APK control SHA-1 and data SHA-256 checksums.")
PYEOF

# Extract uncompressed ARM64 Image from EFI zboot / gzip wrapper with bounded decompression.
TMP_IMG="${BUILD_DIR}/.Image.tmp.$$"
TMP_BB="${BUILD_DIR}/.busybox.tmp.$$"
TMP_SUMS="${BUILD_DIR}/.SHA256SUMS.base.tmp.$$"
trap 'rm -rf "${TMP_DIR}" "${TMP_IMG}" "${TMP_BB}" "${TMP_SUMS}"' EXIT

python3 - "${TMP_DIR}/vmlinuz-virt" "${TMP_IMG}" << 'PYEOF'
import struct, sys, zlib

MAX_KERNEL_BYTES = 128 * 1024 * 1024

def bounded_gunzip(data):
    d = zlib.decompressobj(16 + zlib.MAX_WBITS)
    out = d.decompress(data, MAX_KERNEL_BYTES)
    if d.unconsumed_tail:
        raise SystemExit("decompressed kernel exceeds size limit")
    out += d.flush()
    if len(out) > MAX_KERNEL_BYTES:
        raise SystemExit("decompressed kernel exceeds size limit")
    return out

raw = open(sys.argv[1], "rb").read()
if len(raw) >= 0x40 and raw[0x38:0x3c] == b"ARMd":
    img = raw
elif raw[:2] == b"\x1f\x8b":
    img = bounded_gunzip(raw)
else:
    idx = raw.find(b"\x1f\x8b\x08")
    if idx < 0:
        raise SystemExit("could not locate gzip payload inside vmlinuz-virt")
    img = bounded_gunzip(raw[idx:])

if len(img) < 0x40 or img[0x38:0x3c] != b"ARMd":
    raise SystemExit("decompressed kernel does not have ARM64 Image magic")

text_off, img_size, _ = struct.unpack_from("<QQQ", img, 8)
print(f"Extracted ARM64 Image: {len(img)} bytes (text_offset=0x{text_off:x}, image_size=0x{img_size:x})")
open(sys.argv[2], "wb").write(img)
PYEOF

cp "${TMP_DIR}/busybox.static" "${TMP_BB}"
chmod 0755 "${TMP_BB}"
mv -f "${TMP_IMG}" "${BUILD_DIR}/Image"
mv -f "${TMP_BB}" "${BUILD_DIR}/busybox"
(
    cd "${BUILD_DIR}"
    printf '%s  Image\n%s  busybox\n' "$(sha256_file Image)" "$(sha256_file busybox)" > "${TMP_SUMS}"
)
mv -f "${TMP_SUMS}" "${BUILD_DIR}/SHA256SUMS.base"
echo "Kernel Image and busybox ready in ${BUILD_DIR}"

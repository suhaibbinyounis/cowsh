#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
ROOTFS_DIR="${BUILD_DIR}/rootfs"
INIT_BIN="${ROOT_DIR}/guest/cowsh-init/target/aarch64-unknown-linux-musl/release/cowsh-init"
BUSYBOX_BIN="${COWSH_BUSYBOX:-${BUILD_DIR}/busybox}"
OUT_INITRD="${1:-${BUILD_DIR}/initramfs.cpio.gz}"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1735689600}"

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

if [[ ! -x "${INIT_BIN}" ]]; then
    echo "Building guest/cowsh-init..."
    (cd "${ROOT_DIR}/guest/cowsh-init" && cargo build --locked --release --target aarch64-unknown-linux-musl)
fi

if [[ ! -f "${BUSYBOX_BIN}" ]]; then
    echo "error: busybox binary not found at ${BUSYBOX_BIN}" >&2
    echo "hint: run ./guest/rootfs/fetch-alpine-base.sh first or set COWSH_BUSYBOX=/path/to/busybox" >&2
    exit 1
fi

if [[ "${BUSYBOX_BIN}" == "${BUILD_DIR}/busybox" && -f "${BUILD_DIR}/SHA256SUMS.base" ]]; then
    EXPECTED_BB="$(awk '$2 == "busybox" {print $1}' "${BUILD_DIR}/SHA256SUMS.base")"
    if [[ -n "${EXPECTED_BB}" ]]; then
        ACTUAL_BB="$(sha256_file "${BUSYBOX_BIN}")"
        if [[ "${ACTUAL_BB}" != "${EXPECTED_BB}" ]]; then
            echo "error: busybox SHA-256 mismatch against SHA256SUMS.base (got ${ACTUAL_BB}, expected ${EXPECTED_BB})" >&2
            exit 1
        fi
    fi
fi

rm -rf "${ROOTFS_DIR}"
mkdir -p "${ROOTFS_DIR}"/{bin,sbin,usr/bin,usr/sbin,proc,sys,dev,tmp,etc,root}
chmod 0755 "${ROOTFS_DIR}"/{bin,sbin,usr/bin,usr/sbin,proc,sys,dev,etc}
chmod 1777 "${ROOTFS_DIR}/tmp"
chmod 0700 "${ROOTFS_DIR}/root"

cp "${INIT_BIN}" "${ROOTFS_DIR}/init"
chmod 0755 "${ROOTFS_DIR}/init"

cp "${BUSYBOX_BIN}" "${ROOTFS_DIR}/bin/busybox"
chmod 0755 "${ROOTFS_DIR}/bin/busybox"
ln -sf busybox "${ROOTFS_DIR}/bin/sh"

cat > "${ROOTFS_DIR}/etc/passwd" << 'EOF'
root:x:0:0:root:/root:/bin/sh
EOF
chmod 0644 "${ROOTFS_DIR}/etc/passwd"

cat > "${ROOTFS_DIR}/etc/group" << 'EOF'
root:x:0:
EOF
chmod 0644 "${ROOTFS_DIR}/etc/group"

cat > "${ROOTFS_DIR}/etc/hosts" << 'EOF'
127.0.0.1 localhost cowsh
::1 localhost cowsh
EOF
chmod 0644 "${ROOTFS_DIR}/etc/hosts"

OUT_DIR="$(dirname "${OUT_INITRD}")"
mkdir -p "${OUT_DIR}"
TMP_INITRD="${OUT_DIR}/.$(basename "${OUT_INITRD}").tmp.$$"
trap 'rm -f "${TMP_INITRD}"' EXIT

python3 - "${ROOTFS_DIR}" "${TMP_INITRD}" "${SOURCE_DATE_EPOCH}" << 'PYEOF'
import gzip, os, stat, sys

root_dir = sys.argv[1]
out_path = sys.argv[2]
epoch = int(sys.argv[3]) & 0xffffffff

entries = ["."]
for dirpath, dirnames, filenames in os.walk(root_dir):
    dirnames.sort()
    filenames.sort()
    rel_dir = os.path.relpath(dirpath, root_dir)
    for name in sorted(dirnames + filenames):
        rel = name if rel_dir == "." else f"{rel_dir}/{name}"
        entries.append(rel)
entries.sort()

def write_newc(f, ino, mode, nlink, name_bytes, data):
    name_z = name_bytes + b"\x00"
    namesize = len(name_z)
    filesize = len(data)
    hdr = (
        f"070701{ino:08x}{mode:08x}{0:08x}{0:08x}{nlink:08x}"
        f"{epoch:08x}{filesize:08x}{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{namesize:08x}{0:08x}"
    ).encode("ascii")
    f.write(hdr)
    f.write(name_z)
    hdr_pad = (4 - ((len(hdr) + namesize) % 4)) % 4
    if hdr_pad:
        f.write(b"\x00" * hdr_pad)
    if filesize:
        f.write(data)
        data_pad = (4 - (filesize % 4)) % 4
        if data_pad:
            f.write(b"\x00" * data_pad)

with open(out_path, "wb") as raw_out:
    with gzip.GzipFile(filename="", mode="wb", fileobj=raw_out, compresslevel=9, mtime=0) as gz:
        for idx, rel in enumerate(entries, start=1):
            full = root_dir if rel == "." else os.path.join(root_dir, rel)
            st = os.lstat(full)
            mode = stat.S_IFMT(st.st_mode) | (st.st_mode & 0o7777)
            if stat.S_ISDIR(st.st_mode):
                nlink = 2
                data = b""
            elif stat.S_ISLNK(st.st_mode):
                nlink = 1
                data = os.readlink(full).encode("utf-8", errors="surrogateescape")
            elif stat.S_ISREG(st.st_mode):
                nlink = 1
                with open(full, "rb") as src:
                    data = src.read()
            else:
                raise SystemExit(f"unsupported file type in initramfs: {full}")
            write_newc(gz, idx, mode, nlink, rel.encode("utf-8", errors="surrogateescape"), data)
        write_newc(gz, 0, 0, 1, b"TRAILER!!!", b"")
PYEOF

mv -f "${TMP_INITRD}" "${OUT_INITRD}"
echo "Built ${OUT_INITRD} ($(du -h "${OUT_INITRD}" | cut -f1))"

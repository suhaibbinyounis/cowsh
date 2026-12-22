#!/usr/bin/env bash
set -euo pipefail

# Builds a stripped upstream ARM64 Linux kernel Image for cowsh.
# Intended to run on Linux arm64 (or inside a Linux container / CI runner).

KERNEL_VERSION="${1:-6.12.11}"
if [[ ! "${KERNEL_VERSION}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: invalid KERNEL_VERSION '${KERNEL_VERSION}' (expected X.Y.Z)" >&2
    exit 1
fi
MAJOR="${KERNEL_VERSION%%.*}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build/kernel"
DEFCONFIG="${ROOT_DIR}/guest/kernel/cowsh_arm64_defconfig"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

if [[ "$(uname -s)" != "Linux" ]]; then
    echo "error: build-kernel.sh must run on Linux (found $(uname -s))." >&2
    echo "hint: use GitHub Actions (.github/workflows/build-base-image.yml) or a Linux container." >&2
    exit 1
fi

mkdir -p "${BUILD_DIR}"
TARBALL="${BUILD_DIR}/linux-${KERNEL_VERSION}.tar.xz"
SRC_DIR="${BUILD_DIR}/linux-${KERNEL_VERSION}"
BASE_URL="https://cdn.kernel.org/pub/linux/kernel/v${MAJOR}.x"
if [[ "${BASE_URL}" != https://* ]]; then
    echo "error: kernel download URL must use https://" >&2
    exit 1
fi

if [[ ! -f "${TARBALL}" ]]; then
    URL="${BASE_URL}/linux-${KERNEL_VERSION}.tar.xz"
    echo "Downloading ${URL}..."
    TMP_TAR="${TMP_DIR}/linux-${KERNEL_VERSION}.tar.xz"
    curl -fSL "${URL}" -o "${TMP_TAR}"
    mv -f "${TMP_TAR}" "${TARBALL}"
fi

ACTUAL_SHA="$(sha256_file "${TARBALL}")"
if [[ -n "${KERNEL_SHA256:-}" ]]; then
    if [[ ! "${KERNEL_SHA256}" =~ ^[0-9a-fA-F]{64}$ ]]; then
        echo "error: KERNEL_SHA256 must be 64 hex characters" >&2
        exit 1
    fi
    EXPECTED_SHA="$(printf '%s' "${KERNEL_SHA256}" | tr '[:upper:]' '[:lower:]')"
    if [[ "${ACTUAL_SHA}" != "${EXPECTED_SHA}" ]]; then
        echo "error: kernel tarball SHA-256 mismatch (got ${ACTUAL_SHA}, expected ${EXPECTED_SHA})" >&2
        exit 1
    fi
    echo "Verified kernel tarball against KERNEL_SHA256."
elif command -v gpg >/dev/null 2>&1; then
    SUMS_ASC="${TMP_DIR}/sha256sums.asc"
    if curl -fSL "${BASE_URL}/sha256sums.asc" -o "${SUMS_ASC}"; then
        if gpg --verify "${SUMS_ASC}" >/dev/null 2>&1; then
            EXPECTED_SHA="$(awk -v f="linux-${KERNEL_VERSION}.tar.xz" '$2 == f {print $1}' "${SUMS_ASC}")"
            if [[ -z "${EXPECTED_SHA}" || "${ACTUAL_SHA}" != "${EXPECTED_SHA}" ]]; then
                echo "error: kernel tarball failed gpg-verified sha256sums.asc check" >&2
                exit 1
            fi
            echo "Verified kernel tarball signature and SHA-256 via gpg."
        else
            echo "warning: gpg signature on sha256sums.asc could not be verified (import kernel.org release keys or set KERNEL_SHA256)." >&2
        fi
    else
        echo "warning: could not fetch sha256sums.asc; skipping tarball verification (set KERNEL_SHA256 to pin)." >&2
    fi
else
    echo "warning: KERNEL_SHA256 unset and gpg unavailable; skipping tarball authenticity check." >&2
fi

if [[ ! -d "${SRC_DIR}" ]]; then
    EXTRACT_TMP="${TMP_DIR}/extract"
    mkdir -p "${EXTRACT_TMP}"
    tar -xf "${TARBALL}" -C "${EXTRACT_TMP}"
    if [[ ! -d "${EXTRACT_TMP}/linux-${KERNEL_VERSION}" ]]; then
        echo "error: tarball did not contain linux-${KERNEL_VERSION}/" >&2
        exit 1
    fi
    mv -f "${EXTRACT_TMP}/linux-${KERNEL_VERSION}" "${SRC_DIR}"
fi

export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1735689600}"
export KBUILD_BUILD_TIMESTAMP="${KBUILD_BUILD_TIMESTAMP:-$(date -u -d "@${SOURCE_DATE_EPOCH}" '+%Y-%m-%d %H:%M:%S UTC' 2>/dev/null || date -u -r "${SOURCE_DATE_EPOCH}" '+%Y-%m-%d %H:%M:%S UTC')}"
export KBUILD_BUILD_USER="${KBUILD_BUILD_USER:-cowsh}"
export KBUILD_BUILD_HOST="${KBUILD_BUILD_HOST:-cowsh}"

cp "${DEFCONFIG}" "${SRC_DIR}/arch/arm64/configs/cowsh_defconfig"
make -C "${SRC_DIR}" ARCH=arm64 cowsh_defconfig
make -C "${SRC_DIR}" ARCH=arm64 olddefconfig
for sym in \
    CONFIG_SMP \
    CONFIG_VIRTIO_BLK \
    CONFIG_VIRTIO_NET \
    CONFIG_VIRTIO_VSOCKETS \
    CONFIG_EXT4_FS \
    CONFIG_FUSE_FS \
    CONFIG_VIRTIO_FS \
    CONFIG_STRICT_KERNEL_RWX \
    CONFIG_STACKPROTECTOR_STRONG \
    CONFIG_RANDOMIZE_BASE \
    CONFIG_HARDENED_USERCOPY \
    CONFIG_FORTIFY_SOURCE \
    CONFIG_SLAB_FREELIST_HARDENED \
    CONFIG_SLAB_FREELIST_RANDOM \
    CONFIG_INIT_ON_ALLOC_DEFAULT_ON \
    CONFIG_PANIC_ON_OOPS; do
    if ! grep -q "^${sym}=y$" "${SRC_DIR}/.config"; then
        echo "error: ${sym}=y was dropped during olddefconfig!" >&2
        exit 1
    fi
done
for sym in CONFIG_DEVMEM CONFIG_DEBUG_FS CONFIG_KEXEC CONFIG_IO_URING; do
    if grep -q "^${sym}=[ym]$" "${SRC_DIR}/.config"; then
        echo "error: ${sym} must remain disabled!" >&2
        exit 1
    fi
done
make -C "${SRC_DIR}" ARCH=arm64 -j"$(nproc)" Image

mkdir -p "${ROOT_DIR}/build"
TMP_IMG="${ROOT_DIR}/build/.Image.tmp.$$"
cp "${SRC_DIR}/arch/arm64/boot/Image" "${TMP_IMG}"
mv -f "${TMP_IMG}" "${ROOT_DIR}/build/Image"
TMP_SUMS="${ROOT_DIR}/build/.SHA256SUMS.kernel.tmp.$$"
(cd "${ROOT_DIR}/build" && printf '%s  Image\n' "$(sha256_file Image)" > "${TMP_SUMS}")
mv -f "${TMP_SUMS}" "${ROOT_DIR}/build/SHA256SUMS.kernel"
echo "Built ${ROOT_DIR}/build/Image ($(du -h "${ROOT_DIR}/build/Image" | cut -f1))"

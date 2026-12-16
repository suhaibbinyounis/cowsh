#!/usr/bin/env bash
set -euo pipefail

# Builds a stripped upstream ARM64 Linux kernel Image for cowsh.
# Intended to run on Linux arm64 (or inside a Linux container / CI runner).

KERNEL_VERSION="${1:-6.12.11}"
MAJOR="${KERNEL_VERSION%%.*}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build/kernel"
DEFCONFIG="${ROOT_DIR}/guest/kernel/cowsh_arm64_defconfig"

if [[ "$(uname -s)" != "Linux" ]]; then
    echo "error: build-kernel.sh must run on Linux (found $(uname -s))." >&2
    echo "hint: use GitHub Actions (.github/workflows/build-base-image.yml) or a Linux container." >&2
    exit 1
fi

mkdir -p "${BUILD_DIR}"
TARBALL="${BUILD_DIR}/linux-${KERNEL_VERSION}.tar.xz"
SRC_DIR="${BUILD_DIR}/linux-${KERNEL_VERSION}"

if [[ ! -f "${TARBALL}" ]]; then
    URL="https://cdn.kernel.org/pub/linux/kernel/v${MAJOR}.x/linux-${KERNEL_VERSION}.tar.xz"
    echo "Downloading ${URL}..."
    curl -fSL "${URL}" -o "${TARBALL}"
fi

if [[ ! -d "${SRC_DIR}" ]]; then
    tar -xf "${TARBALL}" -C "${BUILD_DIR}"
fi

cp "${DEFCONFIG}" "${SRC_DIR}/arch/arm64/configs/cowsh_defconfig"
make -C "${SRC_DIR}" ARCH=arm64 cowsh_defconfig
make -C "${SRC_DIR}" ARCH=arm64 olddefconfig
for sym in CONFIG_SMP CONFIG_VIRTIO_BLK CONFIG_VIRTIO_NET CONFIG_VIRTIO_VSOCKETS CONFIG_EXT4_FS CONFIG_FUSE_FS CONFIG_VIRTIO_FS; do
    if ! grep -q "^${sym}=y$" "${SRC_DIR}/.config"; then
        echo "error: ${sym}=y was dropped during olddefconfig!" >&2
        exit 1
    fi
done
make -C "${SRC_DIR}" ARCH=arm64 -j"$(nproc)" Image

mkdir -p "${ROOT_DIR}/build"
cp "${SRC_DIR}/arch/arm64/boot/Image" "${ROOT_DIR}/build/Image"
echo "Built ${ROOT_DIR}/build/Image ($(du -h "${ROOT_DIR}/build/Image" | cut -f1))"

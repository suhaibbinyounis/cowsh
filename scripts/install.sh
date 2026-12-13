#!/usr/bin/env sh
set -eu

REPO="suhaibbinyounis/cowsh"
INSTALL_DIR="${COWSH_INSTALL_DIR:-/usr/local/bin}"

if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != "arm64" ]; then
    echo "error: cowsh requires macOS on Apple Silicon (arm64)" >&2
    exit 1
fi

MACOS_MAJOR="$(sw_vers -productVersion | cut -d. -f1)"
if [ "${MACOS_MAJOR}" -lt 15 ]; then
    echo "error: cowsh requires macOS 15.0 (Sequoia) or newer (found $(sw_vers -productVersion))" >&2
    exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

ASSET_URL="https://github.com/${REPO}/releases/latest/download/cowsh-darwin-arm64.tar.gz"
SHA_URL="https://github.com/${REPO}/releases/latest/download/cowsh-darwin-arm64.tar.gz.sha256"
ENTITLEMENTS_URL="https://raw.githubusercontent.com/${REPO}/main/entitlements.plist"

echo "Downloading cowsh from ${ASSET_URL}..."
curl -fsSL "${ASSET_URL}" -o "${TMP_DIR}/cowsh-darwin-arm64.tar.gz"
curl -fsSL "${SHA_URL}" -o "${TMP_DIR}/cowsh-darwin-arm64.tar.gz.sha256"
curl -fsSL "${ENTITLEMENTS_URL}" -o "${TMP_DIR}/entitlements.plist"

EXPECTED_SHA="$(awk '{print $1}' "${TMP_DIR}/cowsh-darwin-arm64.tar.gz.sha256")"
ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/cowsh-darwin-arm64.tar.gz" | awk '{print $1}')"
if [ -z "${EXPECTED_SHA}" ] || [ "${EXPECTED_SHA}" != "${ACTUAL_SHA}" ]; then
    echo "error: SHA-256 verification failed (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})" >&2
    exit 1
fi

tar -xzf "${TMP_DIR}/cowsh-darwin-arm64.tar.gz" -C "${TMP_DIR}"
chmod +x "${TMP_DIR}/cowsh"
xattr -d com.apple.quarantine "${TMP_DIR}/cowsh" 2>/dev/null || true
codesign --force --sign - --entitlements "${TMP_DIR}/entitlements.plist" "${TMP_DIR}/cowsh"

if [ -w "${INSTALL_DIR}" ]; then
    mv "${TMP_DIR}/cowsh" "${INSTALL_DIR}/cowsh"
else
    echo "Installing cowsh to ${INSTALL_DIR} (requires sudo)..."
    sudo mkdir -p "${INSTALL_DIR}"
    sudo mv "${TMP_DIR}/cowsh" "${INSTALL_DIR}/cowsh"
fi

echo "Installed cowsh to ${INSTALL_DIR}/cowsh"
"${INSTALL_DIR}/cowsh" doctor

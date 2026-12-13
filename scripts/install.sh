#!/usr/bin/env sh
set -eu

REPO="suhaibbinyounis/cowsh"
INSTALL_DIR="${COWSH_INSTALL_DIR:-/usr/local/bin}"
VERSION="${COWSH_VERSION:-latest}"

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

if [ "${VERSION}" = "latest" ]; then
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

ASSET_URL="${BASE_URL}/cowsh-darwin-arm64.tar.gz"
SHA_URL="${BASE_URL}/cowsh-darwin-arm64.tar.gz.sha256"

echo "Downloading cowsh from ${ASSET_URL}..."
curl -fsSL "${ASSET_URL}" -o "${TMP_DIR}/cowsh-darwin-arm64.tar.gz"
curl -fsSL "${SHA_URL}" -o "${TMP_DIR}/cowsh-darwin-arm64.tar.gz.sha256"

EXPECTED_SHA="$(awk '{print $1}' "${TMP_DIR}/cowsh-darwin-arm64.tar.gz.sha256")"
ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/cowsh-darwin-arm64.tar.gz" | awk '{print $1}')"
if [ -z "${EXPECTED_SHA}" ] || [ "${EXPECTED_SHA}" != "${ACTUAL_SHA}" ]; then
    echo "error: SHA-256 verification failed (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})" >&2
    exit 1
fi

# Validate tarball entries before extracting (no path traversal, nested paths, or symlinks).
TAR_LIST="$(tar -tzf "${TMP_DIR}/cowsh-darwin-arm64.tar.gz")"
SAW_BIN=0
while IFS= read -r member; do
    [ -z "${member}" ] && continue
    clean="${member#./}"
    clean="${clean%/}"
    [ -z "${clean}" ] && continue
    case "${clean}" in
        .|entitlements.plist) ;;
        cowsh) SAW_BIN=1 ;;
        *)
            echo "error: release tarball contains unexpected path: ${member}" >&2
            exit 1
            ;;
    esac
done <<EOF
${TAR_LIST}
EOF

if [ "${SAW_BIN}" -ne 1 ]; then
    echo "error: release tarball does not contain cowsh binary" >&2
    exit 1
fi

if tar -tvzf "${TMP_DIR}/cowsh-darwin-arm64.tar.gz" | grep -qvE '^[-d]'; then
    echo "error: release tarball contains non-regular file entries" >&2
    exit 1
fi

EXTRACT_DIR="${TMP_DIR}/extract"
mkdir -p "${EXTRACT_DIR}"
tar -xzf "${TMP_DIR}/cowsh-darwin-arm64.tar.gz" -C "${EXTRACT_DIR}"

if [ ! -f "${EXTRACT_DIR}/cowsh" ] || [ -L "${EXTRACT_DIR}/cowsh" ]; then
    echo "error: extracted cowsh is missing or is a symlink" >&2
    exit 1
fi

ENTITLEMENTS_FILE="${EXTRACT_DIR}/entitlements.plist"
if [ -f "${ENTITLEMENTS_FILE}" ]; then
    if ! grep -q "com.apple.security.hypervisor" "${ENTITLEMENTS_FILE}"; then
        echo "error: packaged entitlements.plist is missing com.apple.security.hypervisor" >&2
        exit 1
    fi
else
    # Fallback for earlier release archives (e.g. v0.1.0) that did not bundle entitlements.plist.
    ENTITLEMENTS_FILE="${TMP_DIR}/entitlements.plist"
    cat > "${ENTITLEMENTS_FILE}" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.hypervisor</key>
    <true/>
</dict>
</plist>
EOF
fi

chmod 755 "${EXTRACT_DIR}/cowsh"
xattr -d com.apple.quarantine "${EXTRACT_DIR}/cowsh" 2>/dev/null || true
codesign --force --sign - --entitlements "${ENTITLEMENTS_FILE}" "${EXTRACT_DIR}/cowsh"
codesign --verify --strict "${EXTRACT_DIR}/cowsh"
if ! codesign -d --entitlements :- "${EXTRACT_DIR}/cowsh" 2>/dev/null | grep -q "com.apple.security.hypervisor"; then
    echo "error: signed binary failed entitlement verification" >&2
    exit 1
fi

if [ -w "${INSTALL_DIR}" ]; then
    cp "${EXTRACT_DIR}/cowsh" "${INSTALL_DIR}/.cowsh.tmp.$$"
    chmod 755 "${INSTALL_DIR}/.cowsh.tmp.$$"
    mv -f "${INSTALL_DIR}/.cowsh.tmp.$$" "${INSTALL_DIR}/cowsh"
else
    echo "Installing cowsh to ${INSTALL_DIR} (requires sudo)..."
    sudo mkdir -p "${INSTALL_DIR}"
    sudo cp "${EXTRACT_DIR}/cowsh" "${INSTALL_DIR}/.cowsh.tmp.$$"
    sudo chmod 755 "${INSTALL_DIR}/.cowsh.tmp.$$"
    sudo mv -f "${INSTALL_DIR}/.cowsh.tmp.$$" "${INSTALL_DIR}/cowsh"
fi

echo "Installed cowsh to ${INSTALL_DIR}/cowsh"
"${INSTALL_DIR}/cowsh" doctor

#!/usr/bin/env sh
set -eu

REPO="suhaibbinyounis/cowsh"
INSTALL_DIR="${COWSH_INSTALL_DIR:-/usr/local/bin}"
REQUESTED_VERSION="${COWSH_VERSION:-latest}"
TOTAL_STEPS=7

step() {
    printf "\n[%s/%s] %s\n" "$1" "${TOTAL_STEPS}" "$2"
}

info() {
    printf "      %s\n" "$1"
}

warn() {
    printf "warning: %s\n" "$1" >&2
}

die() {
    printf "error: %s\n" "$1" >&2
    exit 1
}

format_bytes() {
    awk -v b="${1:-0}" 'BEGIN {
        if (b >= 1048576) printf "%.2f MiB", b / 1048576.0;
        else if (b >= 1024) printf "%.1f KiB", b / 1024.0;
        else printf "%d B", b;
    }'
}

validate_version_tag() {
    if ! printf '%s\n' "$1" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
        die "invalid COWSH_VERSION: $1 (expected vX.Y.Z)"
    fi
}

# Resolve the newest non-draft, non-prerelease v* release that has cowsh-darwin-arm64.tar.gz.
# Outputs: "<tag> <asset_size_bytes>"
resolve_latest_release() {
    API_URL="https://api.github.com/repos/${REPO}/releases?per_page=20"
    API_JSON="$(curl -fsSL --connect-timeout 15 \
        -H "Accept: application/vnd.github+json" \
        -H "Cache-Control: no-cache" \
        -H "User-Agent: cowsh-installer" \
        "${API_URL}" 2>/dev/null || true)"

    if [ -n "${API_JSON}" ] && command -v python3 >/dev/null 2>&1; then
        RESOLVED="$(printf '%s' "${API_JSON}" | python3 -c '
import json, sys
try:
    releases = json.load(sys.stdin)
except Exception:
    sys.exit(0)
if not isinstance(releases, list):
    sys.exit(0)
for rel in releases:
    if rel.get("draft") or rel.get("prerelease"):
        continue
    tag = str(rel.get("tag_name") or "").strip()
    if not tag.startswith("v"):
        continue
    for asset in rel.get("assets") or []:
        if asset.get("name") == "cowsh-darwin-arm64.tar.gz":
            size = int(asset.get("size") or 0)
            print(f"{tag} {size}")
            sys.exit(0)
' 2>/dev/null || true)"
        if [ -n "${RESOLVED}" ]; then
            printf '%s\n' "${RESOLVED}"
            return 0
        fi
    fi

    # Fallback if GitHub API is rate-limited or python3 is unavailable: follow /releases/latest redirect.
    EFFECTIVE_URL="$(curl -fsSLI --connect-timeout 15 \
        -H "Cache-Control: no-cache" \
        -o /dev/null -w "%{url_effective}" \
        "https://github.com/${REPO}/releases/latest" 2>/dev/null || true)"
    case "${EFFECTIVE_URL}" in
        */releases/tag/*)
            TAG="${EFFECTIVE_URL##*/releases/tag/}"
            TAG="${TAG%%\?*}"
            if [ -n "${TAG}" ] && [ "${TAG}" != "latest" ]; then
                printf '%s 0\n' "${TAG}"
                return 0
            fi
            ;;
    esac

    die "could not determine latest cowsh release from GitHub (try setting COWSH_VERSION=vX.Y.Z)"
}

# 1. System requirements
step 1 "Checking system requirements..."
if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != "arm64" ]; then
    die "cowsh requires macOS on Apple Silicon (arm64)"
fi

MACOS_VER="$(sw_vers -productVersion)"
MACOS_MAJOR="$(printf '%s' "${MACOS_VER}" | cut -d. -f1)"
if [ "${MACOS_MAJOR}" -lt 15 ]; then
    die "cowsh requires macOS 15.0 (Sequoia) or newer (found ${MACOS_VER})"
fi
info "macOS ${MACOS_VER} (arm64) detected"

EXISTING_PATH="$(command -v cowsh 2>/dev/null || true)"
EXISTING_VER=""
if [ -n "${EXISTING_PATH}" ] && [ -x "${EXISTING_PATH}" ]; then
    EXISTING_VER="$("${EXISTING_PATH}" --version 2>/dev/null | head -n 1 || true)"
    if [ -n "${EXISTING_VER}" ]; then
        info "Existing installation: ${EXISTING_VER} (${EXISTING_PATH})"
    else
        info "Existing installation: ${EXISTING_PATH}"
    fi
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

# 2. Resolve exact release tag (never rely on cached /releases/latest/download redirects)
step 2 "Resolving cowsh release version..."
ASSET_SIZE=0
if [ "${REQUESTED_VERSION}" = "latest" ]; then
    RESOLVED_PAIR="$(resolve_latest_release)"
    RESOLVED_VERSION="$(printf '%s' "${RESOLVED_PAIR}" | awk '{print $1}')"
    ASSET_SIZE="$(printf '%s' "${RESOLVED_PAIR}" | awk '{print $2}')"
    info "Latest stable release: ${RESOLVED_VERSION}"
else
    validate_version_tag "${REQUESTED_VERSION}"
    RESOLVED_VERSION="${REQUESTED_VERSION}"
    info "Requested release: ${RESOLVED_VERSION}"
fi

BASE_URL="https://github.com/${REPO}/releases/download/${RESOLVED_VERSION}"
ASSET_URL="${BASE_URL}/cowsh-darwin-arm64.tar.gz"
SHA_URL="${BASE_URL}/cowsh-darwin-arm64.tar.gz.sha256"

if [ "${ASSET_SIZE:-0}" -eq 0 ]; then
    PROBED_SIZE="$(curl -fsSLI --connect-timeout 15 \
        -H "Cache-Control: no-cache" \
        "${ASSET_URL}" 2>/dev/null \
        | awk 'tolower($1) == "content-length:" { val = $2 } END { gsub(/\r/, "", val); print val }' || true)"
    case "${PROBED_SIZE}" in
        ""|*[!0-9]*) ASSET_SIZE=0 ;;
        *) ASSET_SIZE="${PROBED_SIZE}" ;;
    esac
fi

# 3. Download release archive & checksum with live progress, size, and speed
ARCHIVE_PATH="${TMP_DIR}/cowsh-darwin-arm64.tar.gz"
SHA_PATH="${TMP_DIR}/cowsh-darwin-arm64.tar.gz.sha256"

if [ "${ASSET_SIZE:-0}" -gt 0 ]; then
    SIZE_LABEL="$(format_bytes "${ASSET_SIZE}")"
    step 3 "Downloading cowsh ${RESOLVED_VERSION} (${SIZE_LABEL})..."
else
    step 3 "Downloading cowsh ${RESOLVED_VERSION}..."
fi
info "Source: ${ASSET_URL}"

CURL_STATS="$(curl -fL --retry 2 --connect-timeout 15 \
    -H "Cache-Control: no-cache" \
    -o "${ARCHIVE_PATH}" \
    -w "%{size_download} %{time_total} %{speed_download}" \
    "${ASSET_URL}")"

DL_BYTES="$(printf '%s' "${CURL_STATS}" | awk '{print $1}')"
DL_SECS="$(printf '%s' "${CURL_STATS}" | awk '{printf "%.2f", $2}')"
DL_SPEED_BPS="$(printf '%s' "${CURL_STATS}" | awk '{printf "%.0f", $3}')"
info "Downloaded $(format_bytes "${DL_BYTES}") in ${DL_SECS}s ($(format_bytes "${DL_SPEED_BPS}")/s)"

info "Downloading SHA-256 checksum..."
curl -fsSL --retry 2 --connect-timeout 15 \
    -H "Cache-Control: no-cache" \
    -o "${SHA_PATH}" \
    "${SHA_URL}"

# 4. Verify SHA-256 and inspect/extract tarball
step 4 "Verifying SHA-256 checksum and extracting archive..."
SHA_LINES="$(awk 'NF > 0 { n++ } END { print n+0 }' "${SHA_PATH}")"
if [ "${SHA_LINES}" -ne 1 ]; then
    die "SHA-256 checksum file must contain exactly one entry (found ${SHA_LINES})"
fi
EXPECTED_SHA="$(awk 'NF > 0 { print tolower($1); exit }' "${SHA_PATH}")"
if ! printf '%s\n' "${EXPECTED_SHA}" | grep -Eq '^[0-9a-f]{64}$'; then
    die "SHA-256 checksum file contains invalid digest: ${EXPECTED_SHA}"
fi
ACTUAL_SHA="$(shasum -a 256 "${ARCHIVE_PATH}" | awk '{print tolower($1)}')"
if [ "${EXPECTED_SHA}" != "${ACTUAL_SHA}" ]; then
    die "SHA-256 verification failed (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"
fi
info "SHA-256 verified (${ACTUAL_SHA})"

# Validate tarball entries before extracting (no path traversal, nested paths, control chars, or symlinks).
TAR_LIST="$(tar -tzf "${ARCHIVE_PATH}")"
if printf '%s' "${TAR_LIST}" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    die "release tarball contains entry with control characters"
fi
TAR_LIST_LINES="$(printf '%s\n' "${TAR_LIST}" | awk 'NF > 0 { n++ } END { print n+0 }')"
TAR_VERBOSE_LINES="$(tar -tvzf "${ARCHIVE_PATH}" | awk 'NF > 0 { n++ } END { print n+0 }')"
if [ "${TAR_LIST_LINES}" -ne "${TAR_VERBOSE_LINES}" ]; then
    die "release tarball contains entry with embedded newlines"
fi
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
            die "release tarball contains unexpected path: ${member}"
            ;;
    esac
done <<EOF
${TAR_LIST}
EOF

if [ "${SAW_BIN}" -ne 1 ]; then
    die "release tarball does not contain cowsh binary"
fi

if tar -tvzf "${ARCHIVE_PATH}" | grep -qvE '^[-d]'; then
    die "release tarball contains non-regular file entries"
fi

EXTRACT_DIR="${TMP_DIR}/extract"
mkdir -p "${EXTRACT_DIR}"
tar -xzf "${ARCHIVE_PATH}" -C "${EXTRACT_DIR}"

if [ ! -f "${EXTRACT_DIR}/cowsh" ] || [ -L "${EXTRACT_DIR}/cowsh" ]; then
    die "extracted cowsh is missing or is a symlink"
fi

ENTITLEMENTS_FILE="${EXTRACT_DIR}/entitlements.plist"
if [ -f "${ENTITLEMENTS_FILE}" ]; then
    if ! grep -q "com.apple.security.hypervisor" "${ENTITLEMENTS_FILE}"; then
        die "packaged entitlements.plist is missing com.apple.security.hypervisor"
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
info "Extracted cowsh binary cleanly"

# 5. Strip quarantine and codesign with Hypervisor.framework entitlement
step 5 "Signing binary with Hypervisor.framework entitlement..."
chmod 755 "${EXTRACT_DIR}/cowsh"
xattr -d com.apple.quarantine "${EXTRACT_DIR}/cowsh" 2>/dev/null || true
codesign --force --sign - --entitlements "${ENTITLEMENTS_FILE}" "${EXTRACT_DIR}/cowsh" >/dev/null 2>&1
codesign --verify --strict "${EXTRACT_DIR}/cowsh"
if ! codesign -d --entitlements :- "${EXTRACT_DIR}/cowsh" 2>/dev/null | grep -q "com.apple.security.hypervisor"; then
    die "signed binary failed entitlement verification"
fi
info "Ad-hoc signature and Hypervisor entitlement verified"

# 6. Stop running pools and install atomically
step 6 "Installing cowsh to ${INSTALL_DIR}/cowsh..."
if [ -x "${INSTALL_DIR}/cowsh" ]; then
    if "${INSTALL_DIR}/cowsh" pool stop >/dev/null 2>&1; then
        info "Stopped running cowsh worker pool"
    fi
fi

find_existing_ancestor() {
    p="$1"
    while [ ! -e "${p}" ]; do
        parent="$(dirname "${p}")"
        if [ "${parent}" = "${p}" ]; then
            break
        fi
        p="${parent}"
    done
    printf '%s\n' "${p}"
}

CAN_WRITE_INSTALL=0
if [ -d "${INSTALL_DIR}" ]; then
    if [ -w "${INSTALL_DIR}" ]; then
        CAN_WRITE_INSTALL=1
    fi
else
    ANCESTOR="$(find_existing_ancestor "${INSTALL_DIR}")"
    if [ -d "${ANCESTOR}" ] && [ -w "${ANCESTOR}" ]; then
        mkdir -p "${INSTALL_DIR}"
        CAN_WRITE_INSTALL=1
    fi
fi

if [ "${CAN_WRITE_INSTALL}" -eq 1 ]; then
    TMP_BIN="$(mktemp "${INSTALL_DIR}/.cowsh.XXXXXX")"
    if ! cp "${EXTRACT_DIR}/cowsh" "${TMP_BIN}" || ! chmod 755 "${TMP_BIN}" || ! mv -f "${TMP_BIN}" "${INSTALL_DIR}/cowsh"; then
        rm -f "${TMP_BIN}"
        die "failed to install cowsh into ${INSTALL_DIR}"
    fi
else
    info "Administrator permission required to write to ${INSTALL_DIR} (sudo)"
    sudo mkdir -p "${INSTALL_DIR}"
    TMP_BIN="$(sudo mktemp "${INSTALL_DIR}/.cowsh.XXXXXX")"
    if ! sudo cp "${EXTRACT_DIR}/cowsh" "${TMP_BIN}" || ! sudo chmod 755 "${TMP_BIN}" || ! sudo mv -f "${TMP_BIN}" "${INSTALL_DIR}/cowsh"; then
        sudo rm -f "${TMP_BIN}"
        die "failed to install cowsh into ${INSTALL_DIR}"
    fi
fi

INSTALLED_VER="$("${INSTALL_DIR}/cowsh" --version 2>/dev/null | head -n 1 || echo "cowsh ${RESOLVED_VERSION}")"
info "Installed ${INSTALLED_VER} at ${INSTALL_DIR}/cowsh"

# Warn if another cowsh earlier in PATH shadows the newly installed binary.
ACTIVE_PATH="$(command -v cowsh 2>/dev/null || true)"
if [ -n "${ACTIVE_PATH}" ] && [ "${ACTIVE_PATH}" != "${INSTALL_DIR}/cowsh" ]; then
    ACTIVE_VER="$("${ACTIVE_PATH}" --version 2>/dev/null | head -n 1 || echo "unknown version")"
    printf "\n" >&2
    warn "Another cowsh binary appears earlier on your PATH and will shadow ${INSTALL_DIR}/cowsh:"
    warn "  Active on PATH: ${ACTIVE_PATH} (${ACTIVE_VER})"
    warn "  Just installed: ${INSTALL_DIR}/cowsh (${INSTALLED_VER})"
    warn "  Fix: remove ${ACTIVE_PATH}, or re-run with COWSH_INSTALL_DIR=\"$(dirname "${ACTIVE_PATH}")\""
fi

# 7. Run health check
step 7 "Running health check (cowsh doctor)..."
"${INSTALL_DIR}/cowsh" doctor

printf "\nDone! %s is ready at %s/cowsh.\n" "${INSTALLED_VER}" "${INSTALL_DIR}"

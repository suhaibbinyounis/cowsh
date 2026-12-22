#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENTITLEMENTS="${ROOT_DIR}/entitlements.plist"
TARGET="${1:-${ROOT_DIR}/target/release/cowsh}"

if [[ ! -f "${ENTITLEMENTS}" ]]; then
    echo "error: entitlements.plist not found at ${ENTITLEMENTS}" >&2
    exit 1
fi

if [[ ! -e "${TARGET}" ]]; then
    echo "error: binary not found at ${TARGET}" >&2
    exit 1
fi

codesign --force --sign - --entitlements "${ENTITLEMENTS}" "${TARGET}"
codesign -d --entitlements :- "${TARGET}" 2>/dev/null | grep -q "com.apple.security.hypervisor"
echo "Signed ${TARGET} with com.apple.security.hypervisor"

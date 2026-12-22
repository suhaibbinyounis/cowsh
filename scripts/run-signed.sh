#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENTITLEMENTS="${ROOT_DIR}/entitlements.plist"
BIN="$1"
shift

needs_sign=1
if codesign --verify --strict "${BIN}" >/dev/null 2>&1 \
    && codesign -d --entitlements :- "${BIN}" 2>/dev/null | grep -q "com.apple.security.hypervisor"; then
    needs_sign=0
fi

if [[ "${needs_sign}" -eq 1 ]]; then
    if ! sign_err="$(codesign --force --sign - --entitlements "${ENTITLEMENTS}" "${BIN}" 2>&1)"; then
        echo "error: codesign failed for ${BIN}:" >&2
        echo "${sign_err}" >&2
        exit 1
    fi
fi

exec "${BIN}" "$@"

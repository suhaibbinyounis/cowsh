#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENTITLEMENTS="${ROOT_DIR}/entitlements.plist"
BIN="$1"
shift

codesign --force --sign - --entitlements "${ENTITLEMENTS}" "${BIN}" >/dev/null 2>&1
exec "${BIN}" "$@"

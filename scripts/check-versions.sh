#!/usr/bin/env bash
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

python3 - <<'PY'
import pathlib, re, sys

root = pathlib.Path(".")
cargo_toml = (root / "Cargo.toml").read_text()

m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', cargo_toml)
if not m:
    sys.exit("check-versions: could not find [workspace.package] version in Cargo.toml")
ver = m.group(1)
errors = []

# 1. Internal [workspace.dependencies] versions in Cargo.toml
for dm in re.finditer(
    r'(?m)^(cowsh-(?:hv|fdt|vmm|sdk))\s*=\s*\{\s*version\s*=\s*"([^"]+)"',
    cargo_toml,
):
    if dm.group(2) != ver:
        errors.append(f"Cargo.toml [workspace.dependencies]: {dm.group(1)} is {dm.group(2)}, expected {ver}")

# 2. Cargo.lock workspace crate versions
lock_path = root / "Cargo.lock"
if lock_path.exists():
    lock = lock_path.read_text()
    for crate in ("cowsh", "cowsh-sdk", "cowsh-vmm", "cowsh-hv", "cowsh-fdt"):
        cm = re.search(
            rf'(?ms)^\[\[package\]\]\s*\nname\s*=\s*"{re.escape(crate)}"\s*\nversion\s*=\s*"([^"]+)"',
            lock,
        )
        if cm and cm.group(1) != ver:
            errors.append(f"Cargo.lock: {crate} is {cm.group(1)}, expected {ver}")

# 2. README.md current-release references (leaves historical milestone links untouched)
readme_path = root / "README.md"
if readme_path.exists():
    readme = readme_path.read_text()
    for bm in re.finditer(r'badge/latest%20release-v([0-9]+\.[0-9]+\.[0-9]+)', readme):
        if bm.group(1) != ver:
            errors.append(f"README.md: latest-release badge is v{bm.group(1)}, expected v{ver}")
    for tm in re.finditer(r'cowsh/releases/tag/v([0-9]+\.[0-9]+\.[0-9]+)', readme):
        if tm.group(1) != ver:
            errors.append(f"README.md: latest-release link is v{tm.group(1)}, expected v{ver}")
    for vm in re.finditer(r'COWSH_VERSION=v([0-9]+\.[0-9]+\.[0-9]+)', readme):
        if vm.group(1) != ver:
            errors.append(f"README.md: COWSH_VERSION example is v{vm.group(1)}, expected v{ver}")
    for rm in re.finditer(r'\*\*Release `([0-9]+\.[0-9]+\.[0-9]+)`\*\*', readme):
        if rm.group(1) != ver:
            errors.append(f"README.md: Release status heading is {rm.group(1)}, expected {ver}")
    for cm in re.finditer(r'`cowsh` \(`([0-9]+\.[0-9]+\.[0-9]+)`\)', readme):
        if cm.group(1) != ver:
            errors.append(f"README.md: cowsh version label is {cm.group(1)}, expected {ver}")

# 3. Release notes doc exists
release_doc = root / "docs" / f"release-{ver}.md"
if not release_doc.exists():
    errors.append(f"docs/release-{ver}.md is missing")

if errors:
    print(f"Version mismatch (source of truth: Cargo.toml = {ver}):", file=sys.stderr)
    for err in errors:
        print(f"  - {err}", file=sys.stderr)
    print(f"\nFix with: ./scripts/bump-version.sh {ver}", file=sys.stderr)
    sys.exit(1)

print(f"check-versions: ok ({ver})")
PY

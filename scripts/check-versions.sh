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

# 3. README.md current-release references (leaves historical milestone links untouched)
readme_path = root / "README.md"
if readme_path.exists():
    readme = readme_path.read_text()
    for cm in re.finditer(r'<code>v([0-9]+\.[0-9]+\.[0-9]+)</code>', readme):
        if cm.group(1) != ver:
            errors.append(f"README.md: hero version badge is v{cm.group(1)}, expected v{ver}")
    for rm in re.finditer(r'docs/release-([0-9]+\.[0-9]+\.[0-9]+)\.md', readme):
        if rm.group(1) != ver:
            errors.append(f"README.md: release notes link is {rm.group(1)}, expected {ver}")
    for rm in re.finditer(r'Release v([0-9]+\.[0-9]+\.[0-9]+)', readme):
        if rm.group(1) != ver:
            errors.append(f"README.md: release label is v{rm.group(1)}, expected v{ver}")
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
    for cm in re.finditer(r'published on crates\.io \(`([0-9]+\.[0-9]+\.[0-9]+)`\)', readme):
        if cm.group(1) != ver:
            errors.append(f"README.md: crates.io version label is {cm.group(1)}, expected {ver}")

# 4. SDK versions
py_proj = root / "sdks" / "python" / "pyproject.toml"
if py_proj.exists():
    pm = re.search(r'(?ms)^\[project\].*?^version\s*=\s*"([^"]+)"', py_proj.read_text())
    if not pm:
        errors.append("sdks/python/pyproject.toml: missing [project] version")
    elif pm.group(1) != ver:
        errors.append(f"sdks/python/pyproject.toml: version is {pm.group(1)}, expected {ver}")

ts_pkg = root / "sdks" / "typescript" / "package.json"
if ts_pkg.exists():
    tm = re.search(r'(?m)^\s*"version"\s*:\s*"([^"]+)"', ts_pkg.read_text())
    if not tm:
        errors.append("sdks/typescript/package.json: missing version")
    elif tm.group(1) != ver:
        errors.append(f"sdks/typescript/package.json: version is {tm.group(1)}, expected {ver}")

# 5. wiki/site.config.mjs reads Cargo.toml dynamically (or pins explicit version)
wiki_cfg = root / "wiki" / "site.config.mjs"
if wiki_cfg.exists():
    wc = wiki_cfg.read_text()
    if "readWorkspaceVersion()" not in wc:
        wm = re.search(r'version:\s*"([0-9]+\.[0-9]+\.[0-9]+)"', wc)
        if not wm:
            errors.append("wiki/site.config.mjs: missing version or readWorkspaceVersion()")
        elif wm.group(1) != ver:
            errors.append(f"wiki/site.config.mjs: version is {wm.group(1)}, expected {ver}")

# 6. Formula/cowsh.rb (warning only; release.yml updates dist/cowsh.rb + tap with verified tarball sha256)
formula_path = root / "Formula" / "cowsh.rb"
if formula_path.exists():
    fm = re.search(r'(?m)^\s*version\s+"([^"]+)"', formula_path.read_text())
    if fm and fm.group(1) != ver:
        print(
            f"check-versions: warning: Formula/cowsh.rb is {fm.group(1)} (Cargo.toml is {ver}; release.yml updates dist/cowsh.rb with the verified release sha256)",
            file=sys.stderr,
        )

# 7. Release notes doc exists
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

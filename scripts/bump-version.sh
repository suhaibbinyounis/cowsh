#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "Usage: $0 <version>  (example: $0 0.4.1)" >&2
    exit 1
fi

NEW_VER="${1#v}"
if [[ ! "$NEW_VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Invalid semver: $NEW_VER (expected X.Y.Z)" >&2
    exit 1
fi

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

OLD_VER="$(python3 - "$NEW_VER" <<'PY'
import pathlib, re, sys

new_ver = sys.argv[1]
root = pathlib.Path(".")

# 1. Read & update Cargo.toml [workspace.package] version and internal [workspace.dependencies]
cargo_path = root / "Cargo.toml"
cargo_text = cargo_path.read_text()
m = re.search(r'(?ms)(^\[workspace\.package\].*?^version\s*=\s*")([^"]+)(")', cargo_text)
if not m:
    sys.exit("Could not find [workspace.package] version in Cargo.toml")
old_ver = m.group(2)
cargo_text = cargo_text[:m.start(2)] + new_ver + cargo_text[m.end(2):]
cargo_text = re.sub(
    r'(?m)^(cowsh-(?:hv|fdt|vmm|sdk)\s*=\s*\{\s*version\s*=\s*")[^"]+(")',
    rf'\g<1>{new_ver}\g<2>',
    cargo_text,
)
cargo_path.write_text(cargo_text)

# 2. Update README.md current-release references (leaves historical milestone links and benchmark callout untouched)
readme_path = root / "README.md"
if readme_path.exists():
    readme = readme_path.read_text()
    readme = re.sub(
        r'(<code>v)[0-9]+\.[0-9]+\.[0-9]+(</code>)',
        rf'\g<1>{new_ver}\g<2>',
        readme,
    )
    readme = re.sub(
        r'(docs/release-)[0-9]+\.[0-9]+\.[0-9]+(\.md)',
        rf'\g<1>{new_ver}\g<2>',
        readme,
    )
    readme = re.sub(
        r'(Release v)[0-9]+\.[0-9]+\.[0-9]+',
        rf'\g<1>{new_ver}',
        readme,
    )
    readme = re.sub(
        r'(badge/latest%20release-v)[0-9]+\.[0-9]+\.[0-9]+',
        rf'\g<1>{new_ver}',
        readme,
    )
    readme = re.sub(
        r'(cowsh/releases/tag/v)[0-9]+\.[0-9]+\.[0-9]+',
        rf'\g<1>{new_ver}',
        readme,
    )
    readme = re.sub(
        r'(COWSH_VERSION=v)[0-9]+\.[0-9]+\.[0-9]+',
        rf'\g<1>{new_ver}',
        readme,
    )
    readme = re.sub(
        r'(\*\*Release `)[0-9]+\.[0-9]+\.[0-9]+(`\*\*)',
        rf'\g<1>{new_ver}\g<2>',
        readme,
    )
    readme = re.sub(
        r'(`cowsh` \(`)[0-9]+\.[0-9]+\.[0-9]+(`\))',
        rf'\g<1>{new_ver}\g<2>',
        readme,
    )
    readme = re.sub(
        r'(published on crates\.io \(`)[0-9]+\.[0-9]+\.[0-9]+(`\))',
        rf'\g<1>{new_ver}\g<2>',
        readme,
    )
    readme_path.write_text(readme)

# 3. Update SDK package metadata
py_proj = root / "sdks" / "python" / "pyproject.toml"
if py_proj.exists():
    py_text = py_proj.read_text()
    py_updated = re.sub(
        r'(?ms)(^\[project\].*?^version\s*=\s*")[^"]+(")',
        rf'\g<1>{new_ver}\g<2>',
        py_text,
        count=1,
    )
    if py_updated != py_text:
        py_proj.write_text(py_updated)

ts_pkg = root / "sdks" / "typescript" / "package.json"
if ts_pkg.exists():
    ts_text = ts_pkg.read_text()
    ts_updated = re.sub(
        r'(?m)^(\s*"version"\s*:\s*")[^"]+(")',
        rf'\g<1>{new_ver}\g<2>',
        ts_text,
        count=1,
    )
    if ts_updated != ts_text:
        ts_pkg.write_text(ts_updated)

# 4. Update targeted version references in wiki/content/*.md (leaves older milestones & measured benchmarks intact)
wiki_content = root / "wiki" / "content"
if wiki_content.is_dir() and old_ver != new_ver:
    for md in sorted(wiki_content.glob("*.md")):
        txt = md.read_text()
        updated = re.sub(
            r'(?m)^(applies_to:\s*cowsh\s+v)[0-9]+\.[0-9]+\.[0-9]+(\+?)$',
            rf'\g<1>{new_ver}\g<2>',
            txt,
        )
        updated = re.sub(
            r'(COWSH_VERSION=v)[0-9]+\.[0-9]+\.[0-9]+',
            rf'\g<1>{new_ver}',
            updated,
        )
        updated = re.sub(
            r'(published on crates\.io \(`)[0-9]+\.[0-9]+\.[0-9]+(`\))',
            rf'\g<1>{new_ver}\g<2>',
            updated,
        )
        if updated != txt:
            md.write_text(updated)

# 5. Note about Formula/cowsh.rb (do not rewrite version/url without matching release tarball sha256)
formula_path = root / "Formula" / "cowsh.rb"
if formula_path.exists():
    print(
        f"Note: Formula/cowsh.rb left unchanged (release.yml generates dist/cowsh.rb with the real tarball SHA-256).",
        file=sys.stderr,
    )

# 6. Scaffold docs/release-<ver>.md if missing
release_doc = root / "docs" / f"release-{new_ver}.md"
if not release_doc.exists():
    release_doc.parent.mkdir(parents=True, exist_ok=True)
    release_doc.write_text(
        f"# cowsh v{new_ver}\n\n"
        f"## Highlights\n\n"
        f"- TODO\n\n"
        f"## Verification\n\n"
        f"- `cargo fmt --all -- --check`\n"
        f"- `cargo clippy --workspace --all-targets -- -D warnings`\n"
        f"- `cargo test --workspace`\n"
    )

print(old_ver)
PY
)"

echo "Bumped version: $OLD_VER -> $NEW_VER"

# Refresh Cargo.lock
if ! cargo update --workspace --offline >/dev/null 2>&1; then
    cargo check --workspace >/dev/null
fi

# Rebuild wiki/dist if wiki/build.mjs is present
if [[ -f wiki/build.mjs ]] && command -v node >/dev/null 2>&1; then
    node wiki/build.mjs
fi

./scripts/check-versions.sh
echo ""
git status -s

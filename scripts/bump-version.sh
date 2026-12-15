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

# 2. Update README.md current-release references (leaves historical milestone links untouched)
readme_path = root / "README.md"
if readme_path.exists():
    readme = readme_path.read_text()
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
    readme_path.write_text(readme)

# 3. Update previous-version references in wiki/content/*.md (leaves older milestones intact)
wiki_content = root / "wiki" / "content"
if wiki_content.is_dir() and old_ver != new_ver:
    for md in sorted(wiki_content.glob("*.md")):
        txt = md.read_text()
        updated = txt.replace(f"v{old_ver}", f"v{new_ver}").replace(old_ver, new_ver)
        if updated != txt:
            md.write_text(updated)

# 4. Scaffold docs/release-<ver>.md if missing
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
if [[ -d /tmp/cowsh-vendor ]]; then
    cargo update --workspace --offline \
        --config 'source.crates-io.replace-with="vendored-sources"' \
        --config 'source.vendored-sources.directory="/tmp/cowsh-vendor"' >/dev/null 2>&1 || true
else
    cargo update --workspace --offline >/dev/null 2>&1 || cargo check --workspace >/dev/null
fi

# Rebuild wiki/dist if wiki/build.mjs is present
if [[ -f wiki/build.mjs ]] && command -v node >/dev/null 2>&1; then
    node wiki/build.mjs
fi

./scripts/check-versions.sh
echo ""
git status -s

#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${COWSH_BIN:-${ROOT_DIR}/target/release/cowsh}"
UPDATE_README=0
RAW_CSV=""

while (($#)); do
    case "$1" in
        --update-readme) UPDATE_README=1; shift ;;
        --raw-csv)
            if (($# < 2)); then
                echo "error: --raw-csv requires a path" >&2
                exit 1
            fi
            RAW_CSV="$2"
            shift 2
            ;;
        *)
            echo "usage: $0 [--update-readme] [--raw-csv PATH]" >&2
            exit 1
            ;;
    esac
done

if [[ ! -x "${BIN}" ]]; then
    echo "Building release binary..."
    cargo build --release -p cowsh-cli
    "${ROOT_DIR}/scripts/sign.sh" "${BIN}"
fi

if [[ "${UPDATE_README}" -eq 0 ]]; then
    if [[ -n "${RAW_CSV}" ]]; then
        exec "${BIN}" bench --raw-csv "${RAW_CSV}"
    fi
    exec "${BIN}" bench
fi

TMP_HOME="$(mktemp -d)"
trap 'rm -rf "${TMP_HOME}"' EXIT

export COWSH_HOME="${TMP_HOME}"
KERNEL_PATH="${ROOT_DIR}/build/Image"
INITRD_PATH="${ROOT_DIR}/build/initramfs.cpio.gz"
if [[ -f "${KERNEL_PATH}" && -f "${INITRD_PATH}" ]]; then
    export COWSH_KERNEL="${KERNEL_PATH}"
    export COWSH_INITRD="${INITRD_PATH}"
fi

FREEZE_OUT="$("${BIN}" freeze)"
echo "${FREEZE_OUT}"
if [[ -z "${RAW_CSV}" ]]; then
    RAW_CSV="${ROOT_DIR}/benchmarks/latest-interleaved.csv"
fi
mkdir -p "$(dirname "${RAW_CSV}")"
BENCH_OUT="$("${BIN}" bench --pool --raw-csv "${RAW_CSV}")"
echo "${BENCH_OUT}"
echo "Raw interleaved samples saved to ${RAW_CSV}"

CHIP="$(sysctl -n machdep.cpu.brand_string)"
MACOS_VER="$(sw_vers -productVersion)"
PKG_VER="$(awk -F'"' '/^version =/{print $2; exit}' "${ROOT_DIR}/Cargo.toml")"
DATE_UTC="$(date -u +%Y-%m-%d)"
MEM_DISK="$(du -sh "${TMP_HOME}/snapshots/default/base.mem" | awk '{print $1}')"

python3 - "${ROOT_DIR}/README.md" "${CHIP}" "${MACOS_VER}" "${PKG_VER}" "${DATE_UTC}" "${FREEZE_OUT}" "${BENCH_OUT}" "${MEM_DISK}" "${ROOT_DIR}" "${RAW_CSV}" << 'PY'
import re
import sys
import os

readme_path, chip, macos_ver, pkg_ver, date_utc, freeze_out, bench_out, mem_disk, root_dir, raw_csv = sys.argv[1:]

freeze_m = re.search(r"Frozen `default` in ([0-9.]+) ms", freeze_out)
cold_m = re.search(
    r"Cold boot: median ([0-9.]+) ms, p95 ([0-9.]+) ms, p99 ([0-9.]+) ms \(min [0-9.]+ ms, max [0-9.]+ ms, n=(\d+)\)",
    bench_out,
)
thaw_m = re.search(
    r"CoW thaw: median ([0-9.]+) ms, p95 ([0-9.]+) ms, p99 ([0-9.]+) ms \(min [0-9.]+ ms, max [0-9.]+ ms, n=(\d+)\)",
    bench_out,
)
thaw_speedup_m = re.search(r"Median speedup \(CoW thaw vs cold\): ([0-9.]+)x", bench_out)
pool_cli_m = re.search(
    r"Pool \(CLI\): median ([0-9.]+) ms, p95 ([0-9.]+) ms, p99 ([0-9.]+) ms \(min [0-9.]+ ms, max [0-9.]+ ms, n=(\d+)\)",
    bench_out,
)
pool_direct_m = re.search(
    r"Pool \(direct socket\): median ([0-9.]+) ms, p95 ([0-9.]+) ms, p99 ([0-9.]+) ms \(min [0-9.]+ ms, max [0-9.]+ ms, n=(\d+)\)",
    bench_out,
)
pool_speedup_m = re.search(
    r"Direct pool hits: (\d+)/(\d+); median speedup vs cold: CLI ([0-9.]+)x, direct ([0-9.]+)x",
    bench_out,
)
raw_csv_rel = os.path.relpath(os.path.abspath(raw_csv), root_dir)
metadata_rel = os.path.splitext(raw_csv_rel)[0] + ".metadata.json"

if not (freeze_m and cold_m and thaw_m and thaw_speedup_m and pool_cli_m and pool_direct_m and pool_speedup_m):
    raise SystemExit(f"failed to parse freeze/bench output:\n{freeze_out}\n{bench_out}")

block = f"""<!-- BENCHMARKS:START -->
> **Latest Benchmark Callout** (`cowsh v{pkg_ver}`, `{chip}`, macOS `{macos_ver}`, `{date_utc}`):
> - **Pooled direct socket (`cowsh pool` worker):** **{pool_direct_m.group(1)} ms** median / **{pool_direct_m.group(2)} ms** p95 / **{pool_direct_m.group(3)} ms** p99 (**{pool_speedup_m.group(4)}x** faster than cold boot, `n={pool_direct_m.group(4)}`, `{pool_speedup_m.group(1)}/{pool_speedup_m.group(2)}` pool hits)
> - **Pooled CLI (`cowsh -s default -c true` with active pool):** **{pool_cli_m.group(1)} ms** median / **{pool_cli_m.group(2)} ms** p95 / **{pool_cli_m.group(3)} ms** p99 (**{pool_speedup_m.group(3)}x** faster than cold boot, `n={pool_cli_m.group(4)}`)
> - **Daemonless CoW thaw (`COWSH_NO_POOL=1 cowsh -s default -c true`):** **{thaw_m.group(1)} ms** median / **{thaw_m.group(2)} ms** p95 / **{thaw_m.group(3)} ms** p99 (**{thaw_speedup_m.group(1)}x** faster than cold boot, `n={thaw_m.group(4)}`)
> - **Cold boot (`cowsh --cold -c true`):** **{cold_m.group(1)} ms** median / **{cold_m.group(2)} ms** p95 / **{cold_m.group(3)} ms** p99 (`n={cold_m.group(4)}`)
> - **Initial snapshot freeze (`cowsh freeze`):** **{freeze_m.group(1)} ms** one-time setup (sparse `base.mem`: `{mem_disk}` on disk for 128 MiB guest RAM; excludes initial one-time bundle download)
> - Raw samples: [`{os.path.basename(raw_csv_rel)}`]({raw_csv_rel}) (cold, thaw, pool CLI, direct pool); run metadata: [`{os.path.basename(metadata_rel)}`]({metadata_rel})
<!-- BENCHMARKS:END -->"""

content = open(readme_path, "r", encoding="utf-8").read()
pattern = re.compile(r"<!-- BENCHMARKS:START -->.*?<!-- BENCHMARKS:END -->", re.DOTALL)
if not pattern.search(content):
    raise SystemExit("BENCHMARKS markers not found in README.md")

updated = pattern.sub(block, content, count=1)
open(readme_path, "w", encoding="utf-8").write(updated)
print(f"Updated benchmark callout in {readme_path}")
PY

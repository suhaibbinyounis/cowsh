#!/usr/bin/env python3
"""Measure pool startup/teardown over repeated runs and write CSV plus metadata."""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parent.parent


def command_value(program: str, *args: str) -> str | None:
    try:
        result = subprocess.run(
            [program, *args], check=True, capture_output=True, text=True
        )
    except (OSError, subprocess.CalledProcessError):
        return None
    return result.stdout.strip()


def run(binary: Path, env: dict[str, str], args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(binary), *args], env=env, capture_output=True, text=True, check=True
    )


_PS_LINE_RE = re.compile(
    r"^\s*(\d+)\s+([A-Z][a-z]{2}\s+[A-Z][a-z]{2}\s+\d+\s+\d{2}:\d{2}:\d{2}\s+\d{4})\s+(.+?)\s*$"
)


def read_process_identities(pids: list[int]) -> dict[int, tuple[str, str]]:
    if not pids:
        return {}
    pid_arg = ",".join(str(pid) for pid in pids)
    result = subprocess.run(
        ["ps", "-p", pid_arg, "-o", "pid=,lstart=,comm="],
        capture_output=True,
        text=True,
        check=False,
    )
    identities: dict[int, tuple[str, str]] = {}
    for line in result.stdout.splitlines():
        match = _PS_LINE_RE.match(line)
        if not match:
            continue
        pid = int(match.group(1))
        lstart = " ".join(match.group(2).split())
        comm = Path(match.group(3)).name
        identities[pid] = (lstart, comm)
    return identities


def tracked_pid_alive(
    pid: int,
    expected_identity: tuple[str, str] | None,
    expected_comm: str,
) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass

    current = read_process_identities([pid]).get(pid)
    if current is None:
        return False
    if expected_identity is not None:
        return current == expected_identity
    return current[1] == expected_comm


def wait_for_shutdown(
    tracked: dict[int, tuple[str, str] | None],
    expected_comm: str,
    run_dir: Path,
) -> None:
    deadline = time.monotonic() + 10
    socket = run_dir / "pool-default.sock"
    pid_file = run_dir / "pool-default.pid"
    while time.monotonic() < deadline:
        still_alive = [
            pid for pid, ident in tracked.items() if tracked_pid_alive(pid, ident, expected_comm)
        ]
        if not still_alive and not socket.exists() and not pid_file.exists():
            return
        time.sleep(0.002)
    remaining = [
        pid for pid, ident in tracked.items() if tracked_pid_alive(pid, ident, expected_comm)
    ]
    raise RuntimeError(f"pool shutdown did not finish; remaining pids: {remaining}")


def main() -> None:
    default_kernel = ROOT / "build/Image"
    default_initrd = ROOT / "build/initramfs.cpio.gz"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release/cowsh")
    parser.add_argument("--kernel", type=Path, default=default_kernel)
    parser.add_argument("--initrd", type=Path, default=default_initrd)
    parser.add_argument("--pool-sizes", default="1,2,4,8")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--output", type=Path, default=ROOT / "benchmarks/pool-lifecycle.csv")
    args = parser.parse_args()

    binary = args.bin.resolve()
    kernel = args.kernel.resolve()
    if not kernel.is_file() and args.kernel == default_kernel:
        fallback_kernel = ROOT / "build/m2-artifact/Image"
        if fallback_kernel.is_file():
            kernel = fallback_kernel.resolve()
    initrd = args.initrd.resolve()
    if not initrd.is_file() and args.initrd == default_initrd:
        fallback_initrd = ROOT / "build/m2-artifact/initramfs.cpio.gz"
        if fallback_initrd.is_file():
            initrd = fallback_initrd.resolve()
    sizes = [int(size.strip()) for size in args.pool_sizes.split(",")]
    if not binary.is_file() or not kernel.is_file() or not initrd.is_file():
        raise SystemExit("release binary, guest kernel, and initrd must all exist")
    if args.runs < 1 or any(size < 1 or size > 64 for size in sizes):
        raise SystemExit("runs must be positive and pool sizes must be between 1 and 64")

    args.output.parent.mkdir(parents=True, exist_ok=True)
    rows: list[dict[str, object]] = []
    guest_kernel = None
    guest_ram_bytes = None

    with tempfile.TemporaryDirectory(prefix="cowsh-pool-lifecycle-") as home:
        env = os.environ.copy()
        env.update({"COWSH_HOME": home, "COWSH_KERNEL": str(kernel), "COWSH_INITRD": str(initrd)})
        env.pop("COWSH_NO_POOL", None)

        freeze_result = run(binary, env, ["freeze", "default"])
        manifest = json.loads((Path(home) / "snapshots/default/manifest.json").read_text())
        guest_ram_bytes = manifest["ram_size"]
        guest_result = run(binary, env | {"COWSH_NO_POOL": "1"}, ["-s", "default", "-c", "uname -r"])
        guest_kernel = guest_result.stdout.strip()

        try:
            for size in sizes:
                for repetition in range(1, args.runs + 1):
                    started = time.perf_counter()
                    run(binary, env, ["pool", "start", "--size", str(size)])
                    startup_wall_ms = (time.perf_counter() - started) * 1000
                    status = json.loads(run(binary, env, ["pool", "status", "--json"]).stdout)
                    pids = [int(status["pid"])]
                    pids.extend(int(pid) for pid in status.get("ready_pids", []))
                    pids.extend(int(pid) for pid in status.get("warming_pids", []))
                    pids.extend(int(pid) for pid in status.get("busy_pids", []))
                    identities = read_process_identities(pids)
                    tracked = {pid: identities.get(pid) for pid in pids}

                    stop_started = time.perf_counter()
                    run(binary, env, ["pool", "stop"])
                    stop_command_ms = (time.perf_counter() - stop_started) * 1000
                    wait_for_shutdown(tracked, binary.name, Path(home) / "run")
                    shutdown_complete_ms = (time.perf_counter() - stop_started) * 1000

                    rows.append(
                        {
                            "pool_size": size,
                            "repetition": repetition,
                            "startup_wall_ms": f"{startup_wall_ms:.6f}",
                            "first_ready_ms": status.get("first_ready_ms"),
                            "full_ready_ms": status.get("full_ready_ms"),
                            "stop_command_ms": f"{stop_command_ms:.6f}",
                            "shutdown_complete_ms": f"{shutdown_complete_ms:.6f}",
                            "coordinator_phys_mib": round(status.get("coordinator_phys_bytes", 0) / 1048576, 4),
                            "workers_phys_mib": round(status.get("workers_phys_bytes", 0) / 1048576, 4),
                            "idle_worker_phys_avg_mib": round(status.get("idle_worker_phys_avg_bytes", 0) / 1048576, 4),
                        }
                    )
                    print(
                        f"size={size} run={repetition}: start={startup_wall_ms:.2f} ms, "
                        f"ready={status.get('full_ready_ms')} ms, "
                        f"stop={stop_command_ms:.2f} ms, complete={shutdown_complete_ms:.2f} ms"
                    )
        finally:
            try:
                run(binary, env, ["pool", "stop"])
            except subprocess.CalledProcessError:
                pass

    fields = [
        "pool_size",
        "repetition",
        "startup_wall_ms",
        "first_ready_ms",
        "full_ready_ms",
        "stop_command_ms",
        "shutdown_complete_ms",
        "coordinator_phys_mib",
        "workers_phys_mib",
        "idle_worker_phys_avg_mib",
    ]
    with args.output.open("w", newline="") as file:
        writer = csv.DictWriter(file, fieldnames=fields, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)

    metadata = {
        "generated_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "cowsh_version": command_value(str(binary), "--version"),
        "host": {
            "machine_model": command_value("sysctl", "-n", "machdep.cpu.brand_string"),
            "os_version": command_value("sw_vers", "-productVersion"),
            "os_build": command_value("sw_vers", "-buildVersion"),
            "kernel_version": command_value("uname", "-r"),
        },
        "guest": {"kernel_version": guest_kernel, "ram_bytes": guest_ram_bytes},
        "pool_sizes": sizes,
        "repetitions_per_size": args.runs,
        "sample_count": len(rows),
        "measurements": [
            "CLI startup wall time",
            "coordinator first/full readiness time",
            "pool stop command wall time",
            "process/socket/PID cleanup completion time",
            "coordinator and worker physical footprint",
        ],
        "snapshot_freeze_ms": (
            float(match.group(1))
            if (match := re.search(r"Frozen `default` in ([0-9.]+) ms", freeze_result.stdout))
            else None
        ),
        "raw_samples": args.output.name,
    }
    args.output.with_suffix(".metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    print(f"Raw samples: {args.output}")
    print(f"Run metadata: {args.output.with_suffix('.metadata.json')}")


if __name__ == "__main__":
    main()

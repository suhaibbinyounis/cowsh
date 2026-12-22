#!/usr/bin/env python3
"""Run repeated pool execution, start/stop lifecycle, and abrupt-termination stress tests."""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parent.parent

_PS_LINE_RE = re.compile(
    r"^\s*(\d+)\s+([A-Z][a-z]{2}\s+[A-Z][a-z]{2}\s+\d+\s+\d{2}:\d{2}:\d{2}\s+\d{4})\s+(.+?)\s*$"
)


def command_value(program: str, *args: str) -> str | None:
    try:
        result = subprocess.run(
            [program, *args], check=True, capture_output=True, text=True
        )
    except (OSError, subprocess.CalledProcessError):
        return None
    return result.stdout.strip()


def run_cmd(
    binary: Path, env: dict[str, str], args: list[str], check: bool = True
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(binary), *args],
        env=env,
        capture_output=True,
        text=True,
        check=check,
    )


def nearest_rank_percentile(sorted_vals: list[float], pct: int) -> float:
    if not sorted_vals:
        return 0.0
    if pct == 50 and len(sorted_vals) % 2 == 0:
        mid = len(sorted_vals) // 2
        return (sorted_vals[mid - 1] + sorted_vals[mid]) / 2.0
    idx = max(1, min(len(sorted_vals), math.ceil(pct * len(sorted_vals) / 100.0)))
    return sorted_vals[idx - 1]


def summarize_latencies(samples: list[float]) -> dict[str, float | int]:
    ordered = sorted(samples)
    return {
        "n": len(ordered),
        "p50_ms": round(nearest_rank_percentile(ordered, 50), 3),
        "p95_ms": round(nearest_rank_percentile(ordered, 95), 3),
        "p99_ms": round(nearest_rank_percentile(ordered, 99), 3),
        "min_ms": round(ordered[0], 3) if ordered else 0.0,
        "max_ms": round(ordered[-1], 3) if ordered else 0.0,
    }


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


def collect_tracked_from_status(status: dict) -> dict[int, tuple[str, str] | None]:
    pids = [int(status["pid"])]
    pids.extend(int(pid) for pid in status.get("ready_pids", []))
    pids.extend(int(pid) for pid in status.get("warming_pids", []))
    pids.extend(int(pid) for pid in status.get("busy_pids", []))
    # Also include any child processes of the coordinator in case a worker just exited/spawned.
    children_res = subprocess.run(
        ["pgrep", "-P", str(status["pid"])],
        capture_output=True,
        text=True,
        check=False,
    )
    for line in children_res.stdout.splitlines():
        line = line.strip()
        if line.isdigit():
            pid = int(line)
            if pid not in pids:
                pids.append(pid)
    identities = read_process_identities(pids)
    return {pid: identities.get(pid) for pid in pids}


def wait_for_shutdown(
    tracked: dict[int, tuple[str, str] | None],
    expected_comm: str,
    run_dir: Path,
    require_files_removed: bool = True,
) -> None:
    deadline = time.monotonic() + 10.0
    socket = run_dir / "pool-default.sock"
    pid_file = run_dir / "pool-default.pid"
    while time.monotonic() < deadline:
        still_alive = [
            pid for pid, ident in tracked.items() if tracked_pid_alive(pid, ident, expected_comm)
        ]
        files_gone = (not require_files_removed) or (
            not socket.exists() and not pid_file.exists()
        )
        if not still_alive and files_gone:
            return
        time.sleep(0.002)
    remaining = [
        pid for pid, ident in tracked.items() if tracked_pid_alive(pid, ident, expected_comm)
    ]
    raise RuntimeError(f"pool shutdown did not finish; remaining pids: {remaining}")


def count_process_fds(pid: int) -> int:
    result = subprocess.run(
        ["lsof", "-n", "-P", "-F", "f", "-p", str(pid)],
        capture_output=True,
        text=True,
        check=True,
    )
    return sum(1 for line in result.stdout.splitlines() if line.startswith("f"))


def wait_idle_status(binary: Path, env: dict[str, str], pool_size: int) -> dict:
    deadline = time.monotonic() + 5.0
    last_status: dict | None = None
    while time.monotonic() < deadline:
        res = run_cmd(binary, env, ["pool", "status", "--json"], check=False)
        if res.returncode == 0 and res.stdout.strip():
            st = json.loads(res.stdout)
            last_status = st
            if st["ready"] >= pool_size and st["warming"] == 0 and st["busy"] == 0:
                return st
        time.sleep(0.005)
    raise RuntimeError(f"pool did not settle idle cleanly; last status: {last_status}")


def snapshot_metrics(binary: Path, env: dict[str, str], pool_size: int) -> dict[str, object]:
    st = wait_idle_status(binary, env, pool_size)
    coord_pid = int(st["pid"])
    proc_count = 1 + int(st["ready"]) + int(st["warming"]) + int(st["busy"])
    return {
        "coord_pid": coord_pid,
        "process_count": proc_count,
        "coord_fd_count": count_process_fds(coord_pid),
        "coord_phys_mib": round(st.get("coordinator_phys_bytes", 0) / 1048576, 3),
        "coord_rss_mib": round(st.get("coordinator_rss_bytes", 0) / 1048576, 3),
        "workers_phys_mib": round(st.get("workers_phys_bytes", 0) / 1048576, 3),
        "workers_rss_mib": round(st.get("workers_rss_bytes", 0) / 1048576, 3),
        "idle_worker_phys_avg_mib": round(
            (st.get("idle_worker_phys_avg_bytes") or 0) / 1048576, 3
        ),
        "hits": int(st.get("hits", 0)),
        "busy_rejects": int(st.get("busy_rejects", 0)),
        "stale_rejects": int(st.get("stale_rejects", 0)),
        "worker_failures": int(st.get("worker_failures", 0)),
        "client_timeouts": int(st.get("client_timeouts", 0)),
    }


def run_sequential_exec_stress(
    binary: Path, env: dict[str, str], pool_size: int, execs: int
) -> dict[str, object]:
    run_cmd(binary, env, ["pool", "start", "--size", str(pool_size)])
    try:
        checkpoints: dict[str, dict[str, object]] = {
            "begin": snapshot_metrics(binary, env, pool_size)
        }
        latencies: list[float] = []
        midpoint = max(1, execs // 2)
        for idx in range(1, execs + 1):
            t0 = time.perf_counter()
            run_cmd(binary, env, ["-s", "default", "-c", "true"])
            latencies.append((time.perf_counter() - t0) * 1000.0)
            if idx == midpoint and execs >= 4:
                checkpoints["mid"] = snapshot_metrics(binary, env, pool_size)
        checkpoints["end"] = snapshot_metrics(binary, env, pool_size)

        end = checkpoints["end"]
        begin = checkpoints["begin"]
        if int(end["worker_failures"]) != 0 or int(end["client_timeouts"]) != 0:
            raise RuntimeError(
                f"unexpected errors during sequential stress: {end}"
            )
        fd_delta = int(end["coord_fd_count"]) - int(begin["coord_fd_count"])
        if fd_delta > 0:
            raise RuntimeError(
                f"coordinator descriptor count grew during sequential stress: "
                f"{begin['coord_fd_count']} -> {end['coord_fd_count']}"
            )
        head_n = min(100, len(latencies))
        return {
            "pool_size": pool_size,
            "executions": execs,
            "hits": end["hits"],
            "busy_rejects": end["busy_rejects"],
            "worker_failures": end["worker_failures"],
            "client_timeouts": end["client_timeouts"],
            "coord_fd_delta": fd_delta,
            "checkpoints": checkpoints,
            "first_window": summarize_latencies(latencies[:head_n]),
            "last_window": summarize_latencies(latencies[-head_n:]),
            "overall": summarize_latencies(latencies),
        }
    finally:
        run_cmd(binary, env, ["pool", "stop"], check=False)


def run_start_stop_cycles(
    binary: Path, env: dict[str, str], run_dir: Path, pool_size: int, cycles: int
) -> dict[str, object]:
    start_ms: list[float] = []
    stop_ms: list[float] = []
    total_worker_failures = 0
    fd_samples: list[dict[str, object]] = []
    phys_samples: list[dict[str, object]] = []

    sample_indices = set(range(1, min(6, cycles + 1)))
    if cycles >= 10:
        mid = cycles // 2
        sample_indices.update(range(mid - 2, mid + 3))
        sample_indices.update(range(max(1, cycles - 4), cycles + 1))

    for cycle in range(1, cycles + 1):
        t_start = time.perf_counter()
        run_cmd(binary, env, ["pool", "start", "--size", str(pool_size)])
        start_dur = (time.perf_counter() - t_start) * 1000.0
        start_ms.append(start_dur)

        st = json.loads(run_cmd(binary, env, ["pool", "status", "--json"]).stdout)
        if int(st["ready"]) < pool_size:
            raise RuntimeError(f"cycle {cycle}: expected ready={pool_size}, got {st['ready']}")
        total_worker_failures += int(st.get("worker_failures", 0))
        tracked = collect_tracked_from_status(st)

        if cycle in sample_indices:
            fd_samples.append({"cycle": cycle, "coord_fds": count_process_fds(int(st["pid"]))})
            phys_samples.append(
                {
                    "cycle": cycle,
                    "coord_phys_mib": round(st.get("coordinator_phys_bytes", 0) / 1048576, 3),
                    "workers_phys_mib": round(st.get("workers_phys_bytes", 0) / 1048576, 3),
                }
            )

        t_stop = time.perf_counter()
        run_cmd(binary, env, ["pool", "stop"])
        wait_for_shutdown(tracked, binary.name, run_dir)
        stop_ms.append((time.perf_counter() - t_stop) * 1000.0)

    if total_worker_failures != 0:
        raise RuntimeError(f"unexpected worker failures during start/stop cycles: {total_worker_failures}")
    if fd_samples and fd_samples[-1]["coord_fds"] > fd_samples[0]["coord_fds"]:
        raise RuntimeError(
            f"coordinator FDs grew across start/stop cycles: "
            f"{fd_samples[0]} -> {fd_samples[-1]}"
        )

    win = min(10, cycles)
    return {
        "pool_size": pool_size,
        "cycles": cycles,
        "worker_failures": total_worker_failures,
        "start_first_window": summarize_latencies(start_ms[:win]),
        "start_last_window": summarize_latencies(start_ms[-win:]),
        "start_overall": summarize_latencies(start_ms),
        "stop_first_window": summarize_latencies(stop_ms[:win]),
        "stop_last_window": summarize_latencies(stop_ms[-win:]),
        "stop_overall": summarize_latencies(stop_ms),
        "fd_begin": fd_samples[0] if fd_samples else None,
        "fd_end": fd_samples[-1] if fd_samples else None,
        "phys_begin": phys_samples[0] if phys_samples else None,
        "phys_end": phys_samples[-1] if phys_samples else None,
    }


def wait_for_busy_worker_pid(binary: Path, env: dict[str, str]) -> tuple[int, dict]:
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        res = run_cmd(binary, env, ["pool", "status", "--json"], check=False)
        if res.returncode == 0 and res.stdout.strip():
            st = json.loads(res.stdout)
            busy = st.get("busy_pids", [])
            if busy:
                return int(busy[0]), st
        time.sleep(0.005)
    raise RuntimeError("timed out waiting for active busy worker PID")


def run_abrupt_termination_stress(
    binary: Path, env: dict[str, str], run_dir: Path, pool_size: int, cycles: int
) -> dict[str, object]:
    coord_kill_cycles = (cycles + 1) // 2
    worker_kill_cycles = cycles // 2

    # Part 1: Repeated coordinator SIGKILL recovery with an in-flight guest.
    for cycle in range(1, coord_kill_cycles + 1):
        run_cmd(binary, env, ["pool", "start", "--size", str(pool_size)])
        st = wait_idle_status(binary, env, pool_size)
        coord_pid = int(st["pid"])
        client = subprocess.Popen(
            [str(binary), "pool", "exec", "--no-fallback", "-c", "echo AB_START; sleep 10"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            _busy_pid, busy_st = wait_for_busy_worker_pid(binary, env)
            tracked = collect_tracked_from_status(busy_st)
            os.kill(coord_pid, signal.SIGKILL)
            client_out, _client_err = client.communicate(timeout=10)
            if client.returncode == 0:
                raise RuntimeError(f"abrupt cycle {cycle}: expected client failure after coord SIGKILL")
            if "AB_START" not in client_out:
                raise RuntimeError(f"abrupt cycle {cycle}: guest did not start before SIGKILL")
            # Every tracked worker and coordinator must vanish cleanly (socket remains stale until cleaned).
            wait_for_shutdown(tracked, binary.name, run_dir, require_files_removed=False)
        finally:
            if client.poll() is None:
                client.kill()
                client.wait()

        # Stale socket query must report running=false and clean up stale files cleanly.
        res = run_cmd(binary, env, ["pool", "status", "--json"])
        stale_st = json.loads(res.stdout)
        if stale_st.get("running") is not False:
            raise RuntimeError(f"abrupt cycle {cycle}: expected running=false after SIGKILL, got {stale_st}")
        if (run_dir / "pool-default.sock").exists() or (run_dir / "pool-default.pid").exists():
            raise RuntimeError(f"abrupt cycle {cycle}: stale socket or pid file not removed after SIGKILL cleanup")
        # Immediate fresh start + exec proves recovery.
        run_cmd(binary, env, ["pool", "start", "--size", str(pool_size)])
        ok_out = run_cmd(binary, env, ["pool", "exec", "--no-fallback", "-c", "echo RECOVERED_OK"])
        if ok_out.stdout.strip() != "RECOVERED_OK":
            raise RuntimeError(f"abrupt cycle {cycle}: unexpected post-recovery output {ok_out.stdout!r}")
        run_cmd(binary, env, ["pool", "stop"])

    # Part 2: Repeated idle + busy worker SIGKILL inside a live pool, checking replenishment & FD stability.
    worker_fd_begin = None
    worker_fd_end = None
    if worker_kill_cycles > 0:
        run_cmd(binary, env, ["pool", "start", "--size", str(pool_size)])
        try:
            st0 = wait_idle_status(binary, env, pool_size)
            worker_fd_begin = count_process_fds(int(st0["pid"]))
            expected_failures = 0
            for _cycle in range(1, worker_kill_cycles + 1):
                st = wait_idle_status(binary, env, pool_size)
                idle_pid = int(st["ready_pids"][0])
                os.kill(idle_pid, signal.SIGKILL)
                expected_failures += 1
                wait_idle_status(binary, env, pool_size)

                client = subprocess.Popen(
                    [str(binary), "pool", "exec", "--no-fallback", "-c", "echo WORKER_START; sleep 10"],
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                try:
                    busy_pid, _ = wait_for_busy_worker_pid(binary, env)
                    busy_ident = read_process_identities([busy_pid]).get(busy_pid)
                    os.kill(busy_pid, signal.SIGKILL)
                    expected_failures += 1
                    client.communicate(timeout=10)
                    if client.returncode == 0:
                        raise RuntimeError("expected caller failure after busy worker SIGKILL")
                    wait_for_shutdown(
                        {busy_pid: busy_ident},
                        binary.name,
                        run_dir,
                        require_files_removed=False,
                    )
                finally:
                    if client.poll() is None:
                        client.kill()
                        client.wait()

                st_after = wait_idle_status(binary, env, pool_size)
                if int(st_after.get("worker_failures", 0)) < expected_failures:
                    raise RuntimeError(
                        f"worker_failures did not track SIGKILL: expected >= {expected_failures}, "
                        f"got {st_after.get('worker_failures')}"
                    )
            st_final = wait_idle_status(binary, env, pool_size)
            worker_fd_end = count_process_fds(int(st_final["pid"]))
            if worker_fd_end > worker_fd_begin:
                raise RuntimeError(
                    f"coordinator FDs grew across worker SIGKILL cycles: {worker_fd_begin} -> {worker_fd_end}"
                )
        finally:
            run_cmd(binary, env, ["pool", "stop"], check=False)

    return {
        "coord_kill_cycles": coord_kill_cycles,
        "worker_kill_cycles": worker_kill_cycles,
        "worker_kill_coord_fd_begin": worker_fd_begin,
        "worker_kill_coord_fd_end": worker_fd_end,
    }


def main() -> None:
    default_kernel = ROOT / "build/Image"
    default_initrd = ROOT / "build/initramfs.cpio.gz"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release/cowsh")
    parser.add_argument("--kernel", type=Path, default=default_kernel)
    parser.add_argument("--initrd", type=Path, default=default_initrd)
    parser.add_argument("--pool-size", type=int, default=4)
    parser.add_argument("--execs", type=int, default=1000)
    parser.add_argument("--cycles", type=int, default=100)
    parser.add_argument("--abrupt-cycles", type=int, default=6)
    parser.add_argument("--output-json", type=Path, default=None)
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
    if not binary.is_file() or not kernel.is_file() or not initrd.is_file():
        raise SystemExit("release binary, guest kernel, and initrd must all exist")

    with tempfile.TemporaryDirectory(prefix="cowsh-pool-stress-") as home:
        home_path = Path(home)
        run_dir = home_path / "run"
        env = os.environ.copy()
        env.update({"COWSH_HOME": home, "COWSH_KERNEL": str(kernel), "COWSH_INITRD": str(initrd)})
        env.pop("COWSH_NO_POOL", None)

        run_cmd(binary, env, ["freeze", "default"])
        guest_kernel = run_cmd(
            binary, env | {"COWSH_NO_POOL": "1"}, ["-s", "default", "-c", "uname -r"]
        ).stdout.strip()

        print(f"=== Running {args.execs} sequential pool executions (size={args.pool_size}) ===")
        seq_res = run_sequential_exec_stress(binary, env, args.pool_size, args.execs)
        print(json.dumps(seq_res, indent=2))

        print(f"\n=== Running {args.cycles} pool start/stop cycles (size={args.pool_size}) ===")
        cycle_res = run_start_stop_cycles(binary, env, run_dir, args.pool_size, args.cycles)
        print(json.dumps(cycle_res, indent=2))

        print(f"\n=== Running {args.abrupt_cycles} abrupt termination recovery cycles ===")
        abrupt_res = run_abrupt_termination_stress(
            binary, env, run_dir, args.pool_size, args.abrupt_cycles
        )
        print(json.dumps(abrupt_res, indent=2))

        report = {
            "generated_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
            "cowsh_version": command_value(str(binary), "--version"),
            "host": {
                "machine_model": command_value("sysctl", "-n", "machdep.cpu.brand_string"),
                "os_version": command_value("sw_vers", "-productVersion"),
                "os_build": command_value("sw_vers", "-buildVersion"),
                "kernel_version": command_value("uname", "-r"),
            },
            "guest_kernel": guest_kernel,
            "sequential_exec": seq_res,
            "start_stop_cycles": cycle_res,
            "abrupt_termination": abrupt_res,
        }
        if args.output_json is not None:
            args.output_json.parent.mkdir(parents=True, exist_ok=True)
            args.output_json.write_text(json.dumps(report, indent=2) + "\n")
            print(f"\nSaved stress report to {args.output_json}")


if __name__ == "__main__":
    main()

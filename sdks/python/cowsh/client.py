"""Zero-dependency Python SDK for cowsh microVMs on Apple Silicon.

Includes both a high-level `Cowsh` client and a direct `CWPL` v4 Unix domain
socket `PoolClient` (using `SCM_RIGHTS` FD passing) for ~2 ms pooled execution.
"""

from __future__ import annotations

import array
import json
import math
import os
import re
import socket
import struct
import subprocess
import threading
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Sequence, Union

CWPL_MAGIC = b"CWPL"
CWPL_VERSION = 4
OP_EXEC = 1
WAKE_MODE_EXEC = 1
EXEC_FLAG_STDIN = 1 << 0
EXEC_FLAG_NET = 1 << 3

RESP_EXIT = 0
RESP_BUSY = 1
RESP_STALE = 2
RESP_ERROR = 3
RESP_DISPATCHED = 6

MAX_FRAME_LEN = 1_048_576
_ENV_KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_SNAPSHOT_NAME_RE = re.compile(r"^[A-Za-z0-9._-]{1,64}$")


class CowshError(RuntimeError):
    """Raised when a cowsh CLI or pool operation fails."""


@dataclass
class ExecResult:
    exit_code: int
    stdout: str
    stderr: str
    used_pool: bool = False


@dataclass
class MatrixTargetResult:
    target: str
    status: str
    exit_code: Optional[int]
    duration_ms: float
    stdout: str
    stderr: str
    error: Optional[str] = None


@dataclass
class MatrixReport:
    total: int
    passed: int
    failed: int
    cancelled: int
    duration_ms: float
    results: List[MatrixTargetResult] = field(default_factory=list)


@dataclass
class CacheStats:
    cache_dir: str
    blob_count: int
    total_bytes: int


def _default_home() -> Path:
    env_home = os.environ.get("COWSH_HOME")
    if env_home:
        return Path(env_home)
    return Path.home() / ".cowsh"


def _validate_snapshot_name(snapshot: str) -> str:
    if (
        not snapshot
        or snapshot.startswith(".")
        or ".." in snapshot
        or "/" in snapshot
        or "\\" in snapshot
        or "\x00" in snapshot
        or not _SNAPSHOT_NAME_RE.match(snapshot)
    ):
        raise ValueError(f"invalid snapshot name: {snapshot!r}")
    return snapshot


def _validate_timeout_secs(timeout_secs: Optional[float]) -> Optional[float]:
    if timeout_secs is None:
        return None
    if isinstance(timeout_secs, bool) or not math.isfinite(timeout_secs) or timeout_secs < 0:
        raise ValueError(f"timeout_secs must be finite and >= 0, got {timeout_secs!r}")
    return float(timeout_secs)


def _normalize_env(
    env: Optional[Union[Sequence[str], Dict[str, str]]],
) -> List[str]:
    if not env:
        return []
    pairs = (
        [f"{k}={v}" for k, v in env.items()]
        if isinstance(env, dict)
        else list(env)
    )
    for entry in pairs:
        if "=" not in entry:
            raise ValueError(f"environment entry must be KEY=VALUE, got {entry!r}")
        key = entry.split("=", 1)[0]
        if not _ENV_KEY_RE.match(key):
            raise ValueError(f"invalid environment variable name: {key!r}")
    return pairs


def _apply_workdir(command: str, workdir: Optional[str]) -> str:
    if not workdir:
        return command
    escaped = workdir.replace("'", "'\\''")
    return f"cd '{escaped}' && {command}"


def _recv_exact(sock: socket.socket, n: int) -> bytes:
    chunks = bytearray()
    while len(chunks) < n:
        chunk = sock.recv(n - len(chunks))
        if not chunk:
            raise EOFError("unexpected EOF from cowsh pool socket")
        chunks.extend(chunk)
    return bytes(chunks)


def _read_frame(sock: socket.socket) -> bytes:
    header = _recv_exact(sock, 4)
    (length,) = struct.unpack("<I", header)
    if length > MAX_FRAME_LEN:
        raise CowshError(f"pool response frame too large: {length} bytes (max {MAX_FRAME_LEN})")
    return _recv_exact(sock, length)


def _encode_exec_request(
    command: str,
    env: Sequence[str],
    *,
    has_stdin: bool,
    net: bool,
    timeout_ms: int,
    rows: int = 24,
    cols: int = 80,
) -> bytes:
    flags = 0
    if has_stdin:
        flags |= EXEC_FLAG_STDIN
    if net:
        flags |= EXEC_FLAG_NET
    cmd_bytes = command.encode("utf-8")
    # Exact CWPL v4 layout:
    # magic(4) + version(u8) + op(u8) + mode(u8) + rows(u16) + cols(u16) + flags(u8)
    # + timeout_ms(u64) + trace_startup(u8) + 3*trace_ticks(u64)
    payload = bytearray()
    payload.extend(CWPL_MAGIC)
    payload.extend(
        struct.pack(
            "<BBBHHBQBQQQ",
            CWPL_VERSION,
            OP_EXEC,
            WAKE_MODE_EXEC,
            rows,
            cols,
            flags,
            timeout_ms,
            0,
            0,
            0,
            0,
        )
    )
    payload.extend(struct.pack("<I", len(cmd_bytes)))
    payload.extend(cmd_bytes)
    payload.extend(struct.pack("<I", len(env)))
    for entry in env:
        eb = entry.encode("utf-8")
        payload.extend(struct.pack("<I", len(eb)))
        payload.extend(eb)
    return struct.pack("<I", len(payload)) + bytes(payload)


class PoolClient:
    """Direct Unix-socket client for a running `cowsh pool` (`CWPL` v4 + `SCM_RIGHTS`)."""

    def __init__(self, snapshot: str = "default", home: Optional[Union[str, Path]] = None):
        self.snapshot = _validate_snapshot_name(snapshot)
        self.home = Path(home) if home is not None else _default_home()
        self.socket_path = self.home / "run" / f"pool-{self.snapshot}.sock"
        self._sock: Optional[socket.socket] = None

    def connect(self) -> "PoolClient":
        if self._sock is not None:
            return self
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(str(self.socket_path))
        self._sock = sock
        return self

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            finally:
                self._sock = None

    def __enter__(self) -> "PoolClient":
        return self.connect()

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def exec(
        self,
        command: str,
        *,
        env: Optional[Union[Sequence[str], Dict[str, str]]] = None,
        stdin: Optional[Union[str, bytes]] = None,
        workdir: Optional[str] = None,
        net: bool = False,
        timeout_secs: Optional[float] = None,
    ) -> Optional[ExecResult]:
        """Executes `command` via the warm pool. Returns `None` if busy/stale so caller can fall back."""
        if self._sock is None:
            self.connect()
        assert self._sock is not None

        effective_cmd = _apply_workdir(command, workdir)
        env_list = _normalize_env(env)
        validated_timeout = _validate_timeout_secs(timeout_secs)
        timeout_ms = int(validated_timeout * 1000) if validated_timeout is not None else 0
        stdin_bytes = stdin.encode("utf-8") if isinstance(stdin, str) else stdin

        def _safe_close(fd: Optional[int]) -> None:
            if fd is not None:
                try:
                    os.close(fd)
                except OSError:
                    pass

        out_r: Optional[int] = None
        out_w: Optional[int] = None
        err_r: Optional[int] = None
        err_w: Optional[int] = None
        cancel_r: Optional[int] = None
        cancel_w: Optional[int] = None
        in_r: Optional[int] = None
        in_w: Optional[int] = None
        dev_null_fd: Optional[int] = None

        t_out: Optional[threading.Thread] = None
        t_err: Optional[threading.Thread] = None
        t_in: Optional[threading.Thread] = None
        t_out_started = False
        t_err_started = False
        t_in_started = False
        cancel_w_closed = False

        stdout_chunks: List[bytes] = []
        stderr_chunks: List[bytes] = []

        def _drain(fd: int, sink: List[bytes]) -> None:
            try:
                while True:
                    data = os.read(fd, 65536)
                    if not data:
                        break
                    sink.append(data)
            finally:
                _safe_close(fd)

        def _feed_stdin(fd: int, payload: bytes) -> None:
            try:
                view = memoryview(payload)
                while view:
                    written = os.write(fd, view)
                    view = view[written:]
            except BrokenPipeError:
                pass
            finally:
                _safe_close(fd)

        try:
            out_r, out_w = os.pipe()
            err_r, err_w = os.pipe()
            cancel_r, cancel_w = os.pipe()
            if stdin_bytes is not None:
                in_r, in_w = os.pipe()
            else:
                dev_null_fd = os.open(os.devnull, os.O_RDONLY)

            stdin_fd = in_r if in_r is not None else dev_null_fd
            assert stdin_fd is not None and out_w is not None and err_w is not None and cancel_r is not None

            t_out = threading.Thread(target=_drain, args=(out_r, stdout_chunks), daemon=True)
            t_err = threading.Thread(target=_drain, args=(err_r, stderr_chunks), daemon=True)
            t_out.start()
            t_out_started = True
            t_err.start()
            t_err_started = True
            if in_w is not None and stdin_bytes is not None:
                t_in = threading.Thread(target=_feed_stdin, args=(in_w, stdin_bytes), daemon=True)
                t_in.start()
                t_in_started = True

            frame = _encode_exec_request(
                effective_cmd,
                env_list,
                has_stdin=stdin_bytes is not None,
                net=net,
                timeout_ms=timeout_ms,
            )
            fds = array.array("i", [stdin_fd, out_w, err_w, cancel_r])
            self._sock.sendmsg(
                [frame],
                [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fds.tobytes())],
            )
        except BaseException:
            if not t_out_started:
                _safe_close(out_r)
            if not t_err_started:
                _safe_close(err_r)
            if not t_in_started:
                _safe_close(in_w)
            _safe_close(cancel_w)
            cancel_w_closed = True
            if t_in is not None and t_in_started:
                t_in.join(timeout=1.0)
            if t_out is not None and t_out_started:
                t_out.join(timeout=1.0)
            if t_err is not None and t_err_started:
                t_err.join(timeout=1.0)
            raise
        finally:
            _safe_close(out_w)
            _safe_close(err_w)
            _safe_close(cancel_r)
            _safe_close(in_r)
            _safe_close(dev_null_fd)

        try:
            while True:
                resp = _read_frame(self._sock)
                if not resp:
                    raise CowshError("empty response from cowsh pool")
                code = resp[0]
                if code == RESP_DISPATCHED:
                    continue
                if code == RESP_EXIT:
                    if len(resp) < 5:
                        raise CowshError("truncated RESP_EXIT frame from cowsh pool")
                    (exit_code,) = struct.unpack("<i", resp[1:5])
                    break
                if code in (RESP_BUSY, RESP_STALE):
                    return None
                if code == RESP_ERROR:
                    msg = resp[2:].decode("utf-8", errors="replace") if len(resp) > 2 else "pool error"
                    raise CowshError(msg)
                raise CowshError(f"unexpected pool response code: {code}")
        finally:
            if not cancel_w_closed:
                _safe_close(cancel_w)
            if t_in is not None and t_in_started:
                t_in.join(timeout=2.0)
            if t_out is not None and t_out_started:
                t_out.join(timeout=2.0)
            if t_err is not None and t_err_started:
                t_err.join(timeout=2.0)

        return ExecResult(
            exit_code=exit_code,
            stdout=b"".join(stdout_chunks).decode("utf-8", errors="replace"),
            stderr=b"".join(stderr_chunks).decode("utf-8", errors="replace"),
            used_pool=True,
        )


class Cowsh:
    """High-level Python client for cowsh microVMs."""

    def __init__(
        self,
        *,
        binary: str = "cowsh",
        home: Optional[Union[str, Path]] = None,
    ):
        self.binary = binary
        self.home = Path(home) if home is not None else _default_home()

    def _env_with_home(self) -> Dict[str, str]:
        env = os.environ.copy()
        env["COWSH_HOME"] = str(self.home)
        return env

    def _run_cli(
        self,
        args: Sequence[str],
        *,
        stdin: Optional[Union[str, bytes]] = None,
    ) -> subprocess.CompletedProcess[bytes]:
        stdin_bytes = stdin.encode("utf-8") if isinstance(stdin, str) else stdin
        return subprocess.run(
            [self.binary, *args],
            input=stdin_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self._env_with_home(),
            check=False,
        )

    def exec(
        self,
        command: str,
        *,
        snapshot: Optional[str] = None,
        workdir: Optional[str] = None,
        env: Optional[Union[Sequence[str], Dict[str, str]]] = None,
        stdin: Optional[Union[str, bytes]] = None,
        net: bool = False,
        net_allow: Optional[Iterable[str]] = None,
        timeout_secs: Optional[float] = None,
        use_pool: bool = True,
    ) -> ExecResult:
        """Executes `command` in a fresh Copy-on-Write Linux microVM."""
        allow_list = [r.strip() for r in (net_allow or []) if r.strip()]
        target_snap = _validate_snapshot_name(snapshot or "default")
        validated_timeout = _validate_timeout_secs(timeout_secs)

        if use_pool and not allow_list:
            sock_path = self.home / "run" / f"pool-{target_snap}.sock"
            if sock_path.exists():
                try:
                    with PoolClient(target_snap, home=self.home) as client:
                        res = client.exec(
                            command,
                            env=env,
                            stdin=stdin,
                            workdir=workdir,
                            net=net,
                            timeout_secs=validated_timeout,
                        )
                        if res is not None:
                            return res
                except (OSError, EOFError):
                    pass

        args: List[str] = []
        if snapshot:
            args.extend(["-s", target_snap])
        if net:
            args.append("--net")
        for rule in allow_list:
            args.extend(["--net-allow", rule])
        if validated_timeout is not None:
            args.extend(["-T", str(validated_timeout)])

        env_list = _normalize_env(env)
        effective_cmd = _apply_workdir(command, workdir)
        if env_list:
            exports = " ".join(
                f"export {entry.split('=', 1)[0]}='{entry.split('=', 1)[1].replace(chr(39), chr(39) + chr(92) + chr(39) + chr(39))}';"
                for entry in env_list
            )
            effective_cmd = f"{exports} {effective_cmd}"

        args.extend(["-c", effective_cmd])
        proc = self._run_cli(args, stdin=stdin)
        return ExecResult(
            exit_code=proc.returncode,
            stdout=proc.stdout.decode("utf-8", errors="replace"),
            stderr=proc.stderr.decode("utf-8", errors="replace"),
            used_pool=False,
        )

    def matrix(
        self,
        targets: Sequence[str],
        command: str,
        *,
        jobs: Optional[int] = None,
        fail_fast: bool = False,
        auto_create: bool = False,
        net: bool = False,
        timeout_secs: Optional[float] = None,
        workdir: Optional[str] = None,
        env: Optional[Union[Sequence[str], Dict[str, str]]] = None,
    ) -> MatrixReport:
        args = ["matrix", "-d", ",".join(targets), "--json"]
        if jobs is not None:
            args.extend(["-j", str(jobs)])
        if fail_fast:
            args.append("--fail-fast")
        if auto_create:
            args.append("--auto-create")
        if net:
            args.append("--net")
        validated_timeout = _validate_timeout_secs(timeout_secs)
        if validated_timeout is not None:
            args.extend(["-T", str(validated_timeout)])
        if workdir:
            args.extend(["-w", workdir])
        for entry in _normalize_env(env):
            args.extend(["-e", entry])
        args.extend(["-c", command])
        proc = self._run_cli(args)
        if not proc.stdout.strip():
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip() or "matrix failed")
        try:
            data = json.loads(proc.stdout.decode("utf-8", errors="replace"))
        except json.JSONDecodeError as exc:
            raise CowshError(f"failed to parse matrix JSON output: {exc}") from exc
        return MatrixReport(
            total=data["total"],
            passed=data["passed"],
            failed=data["failed"],
            cancelled=data.get("cancelled", 0),
            duration_ms=data["duration_ms"],
            results=[
                MatrixTargetResult(
                    target=r["target"],
                    status=r["status"],
                    exit_code=r.get("exit_code"),
                    duration_ms=r["duration_ms"],
                    stdout=r.get("stdout", ""),
                    stderr=r.get("stderr", ""),
                    error=r.get("error"),
                )
                for r in data.get("results", [])
            ],
        )

    def pool_status(self, snapshot: Optional[str] = None) -> Dict[str, object]:
        args = ["pool", "status", "--json"]
        if snapshot:
            args.extend(["-s", snapshot])
        proc = self._run_cli(args)
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())
        try:
            return json.loads(proc.stdout.decode("utf-8", errors="replace"))
        except json.JSONDecodeError as exc:
            raise CowshError(f"failed to parse pool status JSON: {exc}") from exc

    def pool_start(self, snapshot: Optional[str] = None, size: int = 4) -> None:
        args = ["pool", "start", "--size", str(size)]
        if snapshot:
            args.extend(["-s", snapshot])
        proc = self._run_cli(args)
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())

    def pool_stop(self, snapshot: Optional[str] = None) -> None:
        args = ["pool", "stop"]
        if snapshot:
            args.extend(["-s", snapshot])
        proc = self._run_cli(args)
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())

    def build(
        self,
        context: Union[str, Path] = ".",
        *,
        file: Optional[Union[str, Path]] = None,
        tag: Optional[str] = None,
        build_args: Optional[Dict[str, str]] = None,
        no_cache: bool = False,
        force: bool = False,
    ) -> str:
        args = ["build"]
        if file:
            args.extend(["-f", str(file)])
        if tag:
            args.extend(["-t", tag])
        for k, v in (build_args or {}).items():
            args.extend(["--build-arg", f"{k}={v}"])
        if no_cache:
            args.append("--no-cache")
        if force:
            args.append("--force")
        args.append(str(context))
        proc = self._run_cli(args)
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())
        return proc.stdout.decode("utf-8", errors="replace")

    def cache_info(self) -> str:
        proc = self._run_cli(["cache", "info"])
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())
        return proc.stdout.decode("utf-8", errors="replace")

    def cache_prune(self) -> str:
        proc = self._run_cli(["cache", "prune"])
        if proc.returncode != 0:
            raise CowshError(proc.stderr.decode("utf-8", errors="replace").strip())
        return proc.stdout.decode("utf-8", errors="replace")

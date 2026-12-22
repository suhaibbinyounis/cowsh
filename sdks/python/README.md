# cowsh Python SDK

Zero-dependency Python client for [cowsh](https://cowsh.suhaib.in) Copy-on-Write ARM64 Linux microVMs on Apple Silicon.

Includes a direct `CWPL` v4 Unix-socket `PoolClient` (with `SCM_RIGHTS` FD passing) for ~2 ms pooled execution, plus a high-level `Cowsh` client covering `exec`, `matrix`, `build`, `pool_*`, and `cache_*`.

## Install

```bash
pip install -e ./sdks/python
```

## Quickstart

```python
from cowsh import Cowsh, PoolClient

vm = Cowsh()

# Run a command (automatically uses the warm pool if running)
res = vm.exec("uname -a", snapshot="alpine")
print(res.exit_code, res.used_pool, res.stdout)

# Restrict egress to specific domains (blocks private LAN / cloud metadata)
res = vm.exec(
    "curl -sI https://pypi.org | head -n 1",
    snapshot="alpine",
    net_allow=["pypi.org", "*.pythonhosted.org"],
)

# Persistent ~2 ms direct pool socket
with PoolClient("default") as pool:
    for i in range(10):
        out = pool.exec(f"echo run-{i}")
        if out is not None:
            print(out.stdout.strip())

# Parallel cross-distro matrix
report = vm.matrix(["alpine", "ubuntu"], "uname -r")
print(f"{report.passed}/{report.total} passed in {report.duration_ms:.1f} ms")
```

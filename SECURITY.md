# Security Policy

## Supported Versions

Security fixes are applied to the latest minor release series on `main`.

| Version | Supported |
| --- | --- |
| `0.10.x` | Yes |
| `< 0.10.0` | No (upgrade to latest) |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report security issues privately using one of the following methods:

1. **GitHub Security Advisories (preferred):** Use the **"Report a vulnerability"** button under the repository's **Security** tab (`Security -> Advisories -> Report a vulnerability`).
2. **Email:** Send details to `suhaibbinyounis@gmail.com` with `[cowsh security]` in the subject line.

Please include:
- A clear description of the issue and potential impact (e.g., guest-to-host escape, `virtio-fs` path traversal, snapshot/OCI tampering, `--net-allow` bypass, or privilege boundary issue).
- Minimal reproduction steps or a proof of concept.
- Your macOS version, Apple Silicon chip, and `cowsh --version` output.

## Response Timeline

- **Acknowledgment:** Within 72 hours.
- **Triage & fix plan:** Within 7 days for confirmed vulnerabilities.
- **Disclosure:** Coordinated disclosure once a patched release is published on GitHub Releases and crates.io.

## Security Model Note

`cowsh` uses Apple's `Hypervisor.framework` to run each invocation in a hardware-virtualized ARM64 Linux microVM without root privileges. While hardware virtualization provides a strong OS-level isolation boundary, `cowsh` has not yet undergone an independent third-party security audit for running arbitrary untrusted or hostile workloads.

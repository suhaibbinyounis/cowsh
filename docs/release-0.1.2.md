# cowsh v0.1.2 Release Gates

The next release is a reliability release. Keep the scope on lifecycle correctness, state isolation, repeatable measurements, and a verifiable artifact.

## Required before release

- [ ] Run `make fmt`, `make clippy`, and `make test` on the release source; retain complete logs.
- [ ] Run `make test-e2e` on an Apple Silicon Mac with `kern.hv_support=1` and the release guest artifacts.
- [ ] Run `make test-release-pool` against the signed optimized binary on that same host.
- [ ] Verify shutdown while workers are idle, warming, executing, and cancelling; verify workers and coordinator exit and socket/PID files are removed.
- [ ] Verify repeated requests and repeated pool start/stop cycles do not grow coordinator or worker descriptor counts.
- [ ] Verify worker crash recovery, coordinator crash cleanup, client disconnect cancellation, and guest memory isolation between dispatches.
- [ ] Review the VM, vCPU, guest-memory mapping, snapshot mapping/locks, `SCM_RIGHTS` descriptors, pipes, sockets, PID files, child processes, and watcher threads for ownership and error-path cleanup.
- [ ] Keep README and DESIGN statements aligned with implemented devices, snapshot fields, and pool behavior.
- [ ] Publish a reproducible benchmark record with host/OS/guest metadata, raw samples, percentile convention, pool startup/shutdown, memory by pool size, concurrency throughput, replenishment tail latency, and repeated restore measurements.
- [ ] Build the release artifact from the tagged source, sign it with the required Hypervisor entitlement, and publish its SHA-256 checksum alongside the artifact.

## State-isolation acceptance

Each pool dispatch must use a new one-shot worker process and VM restored from the validated snapshot. Before the guest starts work, restore the captured architectural/GIC baseline, rebase the virtual timer to dispatch time, initialize the device bus and queues, clear the previous mailbox exit packet, inject a fresh wake packet, entropy seed, and wall-clock timestamp, and bind that request's I/O. The worker must destroy the VM and exit after one request. Tests must show that guest memory changes from one task do not appear in the next task.

This is an observable-state guarantee for the implemented Hypervisor.framework state and devices. It does not claim that undocumented host-internal state can be inspected or reset.

# cowsh TypeScript / Node SDK

Zero-dependency TypeScript client for [cowsh](https://cowsh.suhaib.in) Copy-on-Write ARM64 Linux microVMs on Apple Silicon.

## Build

```bash
cd sdks/typescript
npm run build
```

## Quickstart

```ts
import { Cowsh } from "cowsh";

const vm = new Cowsh();

// Run a command inside a fresh microVM (uses warm pool automatically if running)
const res = await vm.exec("uname -a", { snapshot: "alpine" });
console.log(res.exitCode, res.stdout);

// Restrict egress to specific domains (blocks private LAN / cloud metadata)
const restricted = await vm.exec("curl -sI https://registry.npmjs.org | head -n 1", {
  snapshot: "alpine",
  netAllow: ["registry.npmjs.org"],
});

// Parallel cross-distro matrix
const report = await vm.matrix(["alpine", "ubuntu"], "uname -r");
console.log(`${report.passed}/${report.total} passed in ${report.duration_ms} ms`);
```

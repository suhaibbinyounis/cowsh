import { spawn } from "node:child_process";

export interface CowshOptions {
  /** Path to the `cowsh` binary (defaults to `"cowsh"` on `PATH`). */
  binary?: string;
  /** Override `COWSH_HOME` (defaults to `~/.cowsh`). */
  home?: string;
}

export interface ExecOptions {
  snapshot?: string;
  workdir?: string;
  env?: Record<string, string> | string[];
  stdin?: string | Buffer;
  net?: boolean;
  /** Egress allowlist rules (domains, wildcards, IPs, or CIDRs; blocks LAN/metadata and implies `net: true`). */
  netAllow?: string[];
  timeoutSecs?: number;
}

export interface ExecResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

export interface MatrixOptions {
  jobs?: number;
  failFast?: boolean;
  autoCreate?: boolean;
  net?: boolean;
  timeoutSecs?: number;
  workdir?: string;
  env?: Record<string, string> | string[];
}

export interface MatrixTargetResult {
  target: string;
  status: string;
  exit_code: number | null;
  duration_ms: number;
  stdout: string;
  stderr: string;
  error?: string | null;
}

export interface MatrixReport {
  total: number;
  passed: number;
  failed: number;
  cancelled: number;
  duration_ms: number;
  results: MatrixTargetResult[];
}

export interface BuildOptions {
  file?: string;
  tag?: string;
  buildArgs?: Record<string, string>;
  noCache?: boolean;
  force?: boolean;
}

export class CowshError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "CowshError";
  }
}

const ENV_KEY_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

function validateTimeoutSecs(timeoutSecs?: number): number | undefined {
  if (timeoutSecs === undefined) return undefined;
  if (!Number.isFinite(timeoutSecs) || timeoutSecs < 0) {
    throw new CowshError(`timeoutSecs must be finite and >= 0, got ${timeoutSecs}`);
  }
  return timeoutSecs;
}

function normalizeEnv(env?: Record<string, string> | string[]): string[] {
  if (!env) return [];
  const pairs = Array.isArray(env)
    ? env
    : Object.entries(env).map(([k, v]) => `${k}=${v}`);
  for (const entry of pairs) {
    const idx = entry.indexOf("=");
    if (idx === -1) {
      throw new CowshError(`environment entry must be KEY=VALUE, got ${JSON.stringify(entry)}`);
    }
    const key = entry.slice(0, idx);
    if (!ENV_KEY_RE.test(key)) {
      throw new CowshError(`invalid environment variable name: ${JSON.stringify(key)}`);
    }
  }
  return pairs;
}

function shellSingleQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function applyWorkdirAndEnv(
  command: string,
  workdir?: string,
  env?: Record<string, string> | string[],
): string {
  let effective = workdir
    ? `cd ${shellSingleQuote(workdir)} && ${command}`
    : command;
  const pairs = normalizeEnv(env);
  if (pairs.length > 0) {
    const exports = pairs
      .map((entry) => {
        const idx = entry.indexOf("=");
        const key = entry.slice(0, idx);
        const val = entry.slice(idx + 1);
        return `export ${key}=${shellSingleQuote(val)};`;
      })
      .join(" ");
    if (exports.length > 0) {
      effective = `${exports} ${effective}`;
    }
  }
  return effective;
}

export class Cowsh {
  private readonly binary: string;
  private readonly home?: string;

  constructor(options: CowshOptions = {}) {
    this.binary = options.binary ?? "cowsh";
    this.home = options.home;
  }

  private runCli(
    args: string[],
    stdin?: string | Buffer,
  ): Promise<ExecResult> {
    return new Promise((resolve, reject) => {
      const env = { ...process.env };
      if (this.home !== undefined) {
        env.COWSH_HOME = this.home;
      }
      const child = spawn(this.binary, args, {
        env,
        stdio: ["pipe", "pipe", "pipe"],
      });
      const stdoutChunks: Buffer[] = [];
      const stderrChunks: Buffer[] = [];
      child.stdout.on("data", (chunk: Buffer) => stdoutChunks.push(chunk));
      child.stderr.on("data", (chunk: Buffer) => stderrChunks.push(chunk));
      child.on("error", (err) => reject(new CowshError(err.message)));
      child.on("close", (code) => {
        resolve({
          exitCode: code ?? 1,
          stdout: Buffer.concat(stdoutChunks).toString("utf8"),
          stderr: Buffer.concat(stderrChunks).toString("utf8"),
        });
      });
      child.stdin.on("error", () => {});
      if (stdin !== undefined) {
        child.stdin.write(stdin);
      }
      child.stdin.end();
    });
  }

  async exec(command: string, options: ExecOptions = {}): Promise<ExecResult> {
    const args: string[] = [];
    if (options.snapshot) {
      args.push("-s", options.snapshot);
    }
    if (options.net) {
      args.push("--net");
    }
    for (const rule of options.netAllow ?? []) {
      const trimmed = rule.trim();
      if (trimmed) {
        args.push("--net-allow", trimmed);
      }
    }
    const timeoutSecs = validateTimeoutSecs(options.timeoutSecs);
    if (timeoutSecs !== undefined) {
      args.push("-T", String(timeoutSecs));
    }
    const effective = applyWorkdirAndEnv(command, options.workdir, options.env);
    args.push("-c", effective);
    return this.runCli(args, options.stdin);
  }

  async matrix(
    targets: string[],
    command: string,
    options: MatrixOptions = {},
  ): Promise<MatrixReport> {
    const args = ["matrix", "-d", targets.join(","), "--json"];
    if (options.jobs !== undefined) {
      args.push("-j", String(options.jobs));
    }
    if (options.failFast) {
      args.push("--fail-fast");
    }
    if (options.autoCreate) {
      args.push("--auto-create");
    }
    if (options.net) {
      args.push("--net");
    }
    const timeoutSecs = validateTimeoutSecs(options.timeoutSecs);
    if (timeoutSecs !== undefined) {
      args.push("-T", String(timeoutSecs));
    }
    if (options.workdir) {
      args.push("-w", options.workdir);
    }
    for (const entry of normalizeEnv(options.env)) {
      args.push("-e", entry);
    }
    args.push("-c", command);
    const res = await this.runCli(args);
    if (!res.stdout.trim()) {
      throw new CowshError(res.stderr.trim() || "cowsh matrix failed");
    }
    try {
      return JSON.parse(res.stdout) as MatrixReport;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new CowshError(`failed to parse matrix JSON output: ${msg}`);
    }
  }

  async poolStatus(snapshot?: string): Promise<Record<string, unknown>> {
    const args = ["pool", "status", "--json"];
    if (snapshot) {
      args.push("-s", snapshot);
    }
    const res = await this.runCli(args);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh pool status failed");
    }
    try {
      return JSON.parse(res.stdout) as Record<string, unknown>;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new CowshError(`failed to parse pool status JSON: ${msg}`);
    }
  }

  async poolStart(snapshot?: string, size = 4): Promise<void> {
    const args = ["pool", "start", "--size", String(size)];
    if (snapshot) {
      args.push("-s", snapshot);
    }
    const res = await this.runCli(args);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh pool start failed");
    }
  }

  async poolStop(snapshot?: string): Promise<void> {
    const args = ["pool", "stop"];
    if (snapshot) {
      args.push("-s", snapshot);
    }
    const res = await this.runCli(args);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh pool stop failed");
    }
  }

  async build(context = ".", options: BuildOptions = {}): Promise<string> {
    const args = ["build"];
    if (options.file) {
      args.push("-f", options.file);
    }
    if (options.tag) {
      args.push("-t", options.tag);
    }
    for (const [k, v] of Object.entries(options.buildArgs ?? {})) {
      args.push("--build-arg", `${k}=${v}`);
    }
    if (options.noCache) {
      args.push("--no-cache");
    }
    if (options.force) {
      args.push("--force");
    }
    args.push(context);
    const res = await this.runCli(args);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh build failed");
    }
    return res.stdout;
  }

  async cacheInfo(): Promise<string> {
    const res = await this.runCli(["cache", "info"]);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh cache info failed");
    }
    return res.stdout;
  }

  async cachePrune(): Promise<string> {
    const res = await this.runCli(["cache", "prune"]);
    if (res.exitCode !== 0) {
      throw new CowshError(res.stderr.trim() || "cowsh cache prune failed");
    }
    return res.stdout;
  }
}

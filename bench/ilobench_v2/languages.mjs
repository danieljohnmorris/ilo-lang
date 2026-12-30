// Language compile/check/run adapters for iloBench v2.
// Only genuinely installed toolchains are executed; missing toolchains report
// `available: false` cleanly rather than simulating results.
// Security:
// - Every child process runs inside a fresh per-candidate temp directory (`cwd`)
//   with a scrubbed minimal environment (never inheriting host secrets from `process.env`).
// - `ilo` / `ilo_clear` execute under `--sandbox --allow-io=stdin --max-steps 500000`.
// - Untrusted non-ilo host languages require explicit opt-in via
//   `allowUnsafeHostExec: true` (`--allow-unsafe-host-exec` or
//   `ILOBENCH_ALLOW_UNSAFE_HOST_EXEC=1`), intended for an isolated container/VM.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const ILO = process.env.ILO_BIN || "ilo";
const PYTHON = fs.existsSync("/opt/homebrew/bin/python3") ? "/opt/homebrew/bin/python3" : "python3";

export function which(bin) {
  if (path.isAbsolute(bin)) {
    try {
      fs.accessSync(bin, fs.constants.X_OK);
      return bin;
    } catch {
      return null;
    }
  }
  const home = os.homedir();
  const dirs = [
    ...(process.env.PATH || "").split(path.delimiter),
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/local/go/bin",
    path.join(home, ".local/bin"),
    path.join(home, ".cargo/bin"),
  ].filter(Boolean);
  for (const dir of dirs) {
    const full = path.join(dir, bin);
    try {
      fs.accessSync(full, fs.constants.X_OK);
      return full;
    } catch {}
  }
  return null;
}

export function minimalEnv(workDir, extra = {}) {
  const home = os.homedir();
  const searchDirs = [
    ...(process.env.PATH || "").split(path.delimiter),
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/local/go/bin",
    path.join(home, ".local/bin"),
    path.join(home, ".cargo/bin"),
    "/usr/bin",
    "/bin",
  ].filter(Boolean);
  const safePath = [...new Set(searchDirs)].join(path.delimiter);
  return {
    PATH: safePath,
    HOME: workDir,
    TMPDIR: workDir,
    TEMP: workDir,
    TMP: workDir,
    LANG: "C.UTF-8",
    LC_ALL: "C.UTF-8",
    ...extra,
  };
}

export function compilerEnv(workDir, extra = {}) {
  const home = os.homedir();
  return minimalEnv(workDir, {
    RUSTUP_HOME: process.env.RUSTUP_HOME || path.join(home, ".rustup"),
    CARGO_HOME: process.env.CARGO_HOME || path.join(home, ".cargo"),
    GOCACHE: path.join(workDir, ".gocache"),
    GOPATH: path.join(workDir, ".gopath"),
    ZIG_LOCAL_CACHE_DIR: path.join(workDir, ".zig-local-cache"),
    ZIG_GLOBAL_CACHE_DIR: path.join(workDir, ".zig-global-cache"),
    ...extra,
  });
}

export function runCmd(cmd, args, { stdin = "", timeoutMs = 10000, cwd, env = {}, isCompiler = false } = {}) {
  const t0 = performance.now();
  const resolved = which(cmd) || cmd;
  const workDir = cwd || os.tmpdir();
  const r = spawnSync(resolved, args, {
    input: stdin,
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 2 * 1024 * 1024,
    cwd: workDir,
    env: isCompiler ? compilerEnv(workDir, env) : minimalEnv(workDir, env),
  });
  const wallMs = performance.now() - t0;
  return {
    ok: r.status === 0 && !r.error,
    status: r.status,
    stdout: String(r.stdout || "").replace(/\r\n/g, "\n").trimEnd(),
    stderr: String(r.stderr || r.error?.message || "").trim().slice(0, 2000),
    wallMs,
  };
}

export function median(nums) {
  if (!nums.length) return null;
  const s = [...nums].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

export const LANGUAGES = {
  ilo: {
    label: "ilo (.@)",
    ext: ".@",
    bin: ILO,
    sandboxed: true,
    promptHint: "Write a standalone ilo 2.0.0 program with a `main>t` entry function. Read stdin with `default-on-err rdin \"\"` (full string) or `default-on-err rdinl []` (list of lines), and print lines with `prnt ...` (or return the final output string from `main>t`).",
    check: (file, cwd) => runCmd(ILO, ["check", "--sandbox", "--allow-io=stdin", "--max-steps", "500000", "--json", file], { cwd, env: { ILO_OUTPUT: "compact" } }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd(ILO, ["--sandbox", "--allow-io=stdin", "--max-steps", "500000", "--no-hints", file], { stdin, cwd }),
  },
  ilo_clear: {
    label: "ilo-clear (.iloc)",
    ext: ".iloc",
    bin: ILO,
    sandboxed: true,
    promptHint: "Write a standalone ilo-clear (.iloc) program for ilo 2.0.0 with `fn main() -> text { ... }`. Read stdin with `unwrap_or(rdin(), \"\")` (full string) or `unwrap_or(rdinl(), [])` (list of lines), and print lines with `print(...)` (or return the final output text from `main`).",
    check: (file, cwd) => runCmd(ILO, ["check", "--sandbox", "--allow-io=stdin", "--max-steps", "500000", "--json", file], { cwd, env: { ILO_OUTPUT: "compact" } }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd(ILO, ["--sandbox", "--allow-io=stdin", "--max-steps", "500000", "--no-hints", file], { stdin, cwd }),
  },
  python: {
    label: "Python 3",
    ext: ".py",
    bin: PYTHON,
    sandboxed: false,
    promptHint: "Write a standalone Python 3 script (stdlib only) that reads stdin and prints the exact required output.",
    check: (file, cwd) => runCmd(PYTHON, ["-m", "py_compile", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd(PYTHON, ["-I", file], { stdin, cwd }),
  },
  ruby: {
    label: "Ruby",
    ext: ".rb",
    bin: "ruby",
    sandboxed: false,
    promptHint: "Write a standalone Ruby script (stdlib only) that reads stdin and prints the exact required output.",
    check: (file, cwd) => runCmd("ruby", ["-c", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("ruby", ["--disable-gems", file], { stdin, cwd }),
  },
  javascript: {
    label: "JavaScript (Node)",
    ext: ".mjs",
    bin: "node",
    sandboxed: false,
    promptHint: "Write a standalone Node.js ESM script (stdlib only, e.g. `import fs from 'node:fs'`) that reads stdin (`fs.readFileSync(0, 'utf8')`) and prints the exact required output.",
    check: (file, cwd) => runCmd("node", ["--check", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("node", [file], { stdin, cwd }),
  },
  typescript: {
    label: "TypeScript (tsx)",
    ext: ".ts",
    bin: "tsx",
    sandboxed: false,
    promptHint: "Write a standalone TypeScript script (Node stdlib only, e.g. `import fs from 'node:fs'`) that reads stdin (`fs.readFileSync(0, 'utf8')`) and prints the exact required output.",
    check: null,
    compile: null,
    exec: (file, stdin, cwd) => runCmd("tsx", [file], { stdin, cwd }),
  },
  php: {
    label: "PHP",
    ext: ".php",
    bin: "php",
    sandboxed: false,
    promptHint: "Write a standalone PHP CLI script (`<?php ...`) that reads stdin (`stream_get_contents(STDIN)`) and prints the exact required output.",
    check: (file, cwd) => runCmd("php", ["-l", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("php", [file], { stdin, cwd }),
  },
  bash: {
    label: "Bash",
    ext: ".sh",
    bin: "bash",
    sandboxed: false,
    promptHint: "Write a standalone Bash script (standard POSIX tools / awk / sort allowed) that reads stdin and prints the exact required output.",
    check: (file, cwd) => runCmd("bash", ["-n", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("bash", [file], { stdin, cwd }),
  },
  zig: {
    label: "Zig",
    ext: ".zig",
    bin: "zig",
    sandboxed: false,
    promptHint: "Write a standalone Zig 0.14/0.15 program (`pub fn main() !void`) using stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out, cwd) => runCmd("zig", ["build-exe", file, "-O", "ReleaseFast", `-femit-bin=${out}`], { timeoutMs: 30000, cwd, isCompiler: true }),
    exec: (bin, stdin, cwd) => runCmd(bin, [], { stdin, cwd }),
  },
  go: {
    label: "Go",
    ext: ".go",
    bin: "go",
    sandboxed: false,
    promptHint: "Write a standalone Go program (`package main`) using stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out, cwd) => runCmd("go", ["build", "-o", out, file], { timeoutMs: 30000, cwd, isCompiler: true }),
    exec: (bin, stdin, cwd) => runCmd(bin, [], { stdin, cwd }),
  },
  rust: {
    label: "Rust",
    ext: ".rs",
    bin: "rustc",
    sandboxed: false,
    promptHint: "Write a standalone Rust program (`fn main()`) using std only (no external crates) that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out, cwd) => runCmd("rustc", ["--edition=2021", "-C", "opt-level=3", file, "-o", out], { timeoutMs: 30000, cwd, isCompiler: true }),
    exec: (bin, stdin, cwd) => runCmd(bin, [], { stdin, cwd }),
  },
  ocaml: {
    label: "OCaml",
    ext: ".ml",
    bin: "ocamlopt",
    sandboxed: false,
    promptHint: "Write a standalone OCaml program using Stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out, cwd) => runCmd("ocamlopt", ["-o", out, file], { timeoutMs: 30000, cwd, isCompiler: true }),
    exec: (bin, stdin, cwd) => runCmd(bin, [], { stdin, cwd }),
  },
  rattle: {
    label: "Rattle",
    ext: ".rt",
    bin: "rattle",
    sandboxed: false,
    promptHint: "Write a standalone Rattle program that reads stdin and prints the exact required output.",
    check: (file, cwd) => runCmd("rattle", ["check", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("rattle", ["run", file], { stdin, cwd }),
  },
  blood: {
    label: "Blood",
    ext: ".bl",
    bin: "blood",
    sandboxed: false,
    promptHint: "Write a standalone Blood program that reads stdin and prints the exact required output.",
    check: (file, cwd) => runCmd("blood", ["check", file], { cwd }),
    compile: null,
    exec: (file, stdin, cwd) => runCmd("blood", ["run", file], { stdin, cwd }),
  },
  ftlc: {
    label: "FTLC (C23)",
    ext: ".c",
    bin: "ftlc",
    sandboxed: false,
    promptHint: "Write a standalone C23 program (stdlib only) for FTLC that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out, cwd) => runCmd("ftlc", [file, "-o", out], { timeoutMs: 30000, cwd }),
    exec: (bin, stdin, cwd) => runCmd(bin, [], { stdin, cwd }),
  },
};

export function detectAvailableLanguages() {
  const out = {};
  for (const [k, cfg] of Object.entries(LANGUAGES)) {
    out[k] = Boolean(which(cfg.bin));
  }
  return out;
}

export function evaluateCandidate(langKey, code, cases, { benchRuns = 5, allowUnsafeHostExec = false } = {}) {
  const cfg = LANGUAGES[langKey];
  if (!cfg) throw new Error(`unknown language ${langKey}`);
  if (!which(cfg.bin)) {
    return { available: false, passed: false, error: `toolchain_missing:${cfg.bin}` };
  }
  if (!cfg.sandboxed && !allowUnsafeHostExec) {
    return {
      available: true,
      static_ok: false,
      compile_ms: null,
      exec_median_ms: null,
      passed: false,
      error: "unsafe_host_exec_disabled",
      diagnostic: `${cfg.label} executes untrusted model code on the host without a capability sandbox; pass --allow-unsafe-host-exec (or set ILOBENCH_ALLOW_UNSAFE_HOST_EXEC=1) inside an isolated container/VM.`,
      cases: [],
    };
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `ilobench2-${langKey}-`));
  try {
    const src = path.join(dir, `prog${cfg.ext}`);
    const bin = path.join(dir, "prog_bin");
    fs.writeFileSync(src, code);

    let checkRes = { ok: true, stdout: "", stderr: "", wallMs: 0 };
    if (cfg.check) {
      checkRes = cfg.check(src, dir);
      if (!checkRes.ok) {
        return {
          available: true,
          static_ok: false,
          compile_ms: Number(checkRes.wallMs.toFixed(2)),
          exec_median_ms: null,
          passed: false,
          diagnostic: checkRes.stdout || checkRes.stderr,
          cases: [],
        };
      }
    }

    let target = src;
    let compileMs = checkRes.wallMs;
    if (cfg.compile) {
      const comp = cfg.compile(src, bin, dir);
      compileMs += comp.wallMs;
      if (!comp.ok) {
        return {
          available: true,
          static_ok: false,
          compile_ms: Number(compileMs.toFixed(2)),
          exec_median_ms: null,
          passed: false,
          diagnostic: comp.stderr || comp.stdout,
          cases: [],
        };
      }
      target = bin;
    }

    const results = [];
    for (const tc of cases) {
      const r = cfg.exec(target, tc.stdin, dir);
      const ok = r.ok && r.stdout === tc.expected;
      results.push({ ok, actual: r.ok ? r.stdout : `ERR:${r.stderr || r.stdout}`, wallMs: r.wallMs });
    }
    const passed = results.every((r) => r.ok);
    let execMedianMs = null;
    if (passed && cases.length > 0 && benchRuns > 0) {
      const times = [];
      for (let i = 0; i < benchRuns; i++) {
        const tr = cfg.exec(target, cases[0].stdin, dir);
        if (!tr.ok || tr.stdout !== cases[0].expected) {
          return {
            available: true,
            static_ok: true,
            compile_ms: Number(compileMs.toFixed(2)),
            exec_median_ms: null,
            passed: false,
            diagnostic: `Timed run ${i + 1}/${benchRuns} failed or produced mismatched output: ${tr.stderr || tr.stdout}`,
            cases: results,
          };
        }
        times.push(tr.wallMs);
      }
      execMedianMs = Number(median(times).toFixed(2));
    }
    return {
      available: true,
      static_ok: true,
      compile_ms: Number(compileMs.toFixed(2)),
      exec_median_ms: execMedianMs,
      passed,
      diagnostic: "",
      cases: results,
    };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

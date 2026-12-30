// Language compile/check/run adapters for iloBench v2.
// Only genuinely installed toolchains are executed; missing toolchains report
// `available: false` cleanly rather than simulating results.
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

function runCmd(cmd, args, { stdin = "", timeoutMs = 10000, cwd = undefined, env = {} } = {}) {
  const t0 = performance.now();
  const resolved = which(cmd) || cmd;
  const r = spawnSync(resolved, args, {
    input: stdin,
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 2 * 1024 * 1024,
    cwd,
    env: { ...process.env, ...env },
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

function median(nums) {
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
    promptHint: "Write a standalone ilo 2.0.0 program with a `main>t` entry function. Read stdin with `default-on-err rdin \"\"` (full string) or `default-on-err rdinl []` (list of lines), and print lines with `prnt ...` (or return the final output string from `main>t`).",
    check: (file) => runCmd(ILO, ["check", "--json", file], { env: { ILO_OUTPUT: "compact" } }),
    compile: null,
    exec: (file, stdin) => runCmd(ILO, ["--no-hints", file], { stdin }),
  },
  ilo_clear: {
    label: "ilo-clear (.iloc)",
    ext: ".iloc",
    bin: ILO,
    promptHint: "Write a standalone ilo-clear (.iloc) program for ilo 2.0.0 with `fn main() -> text { ... }`. Read stdin with `unwrap_or(rdin(), \"\")` (full string) or `unwrap_or(rdinl(), [])` (list of lines), and print lines with `print(...)` (or return the final output text from `main`).",
    check: (file) => runCmd(ILO, ["check", "--json", file], { env: { ILO_OUTPUT: "compact" } }),
    compile: null,
    exec: (file, stdin) => runCmd(ILO, ["--no-hints", file], { stdin }),
  },
  python: {
    label: "Python 3",
    ext: ".py",
    bin: PYTHON,
    promptHint: "Write a standalone Python 3 script (stdlib only) that reads stdin and prints the exact required output.",
    check: (file) => runCmd(PYTHON, ["-m", "py_compile", file]),
    compile: null,
    exec: (file, stdin) => runCmd(PYTHON, [file], { stdin }),
  },
  ruby: {
    label: "Ruby",
    ext: ".rb",
    bin: "ruby",
    promptHint: "Write a standalone Ruby script (stdlib only) that reads stdin and prints the exact required output.",
    check: (file) => runCmd("ruby", ["-c", file]),
    compile: null,
    exec: (file, stdin) => runCmd("ruby", ["--disable-gems", file], { stdin }),
  },
  javascript: {
    label: "JavaScript (Node)",
    ext: ".mjs",
    bin: "node",
    promptHint: "Write a standalone Node.js ESM script (stdlib only, e.g. `import fs from 'node:fs'`) that reads stdin (`fs.readFileSync(0, 'utf8')`) and prints the exact required output.",
    check: (file) => runCmd("node", ["--check", file]),
    compile: null,
    exec: (file, stdin) => runCmd("node", [file], { stdin }),
  },
  typescript: {
    label: "TypeScript (tsx)",
    ext: ".ts",
    bin: "tsx",
    promptHint: "Write a standalone TypeScript script (Node stdlib only, e.g. `import fs from 'node:fs'`) that reads stdin (`fs.readFileSync(0, 'utf8')`) and prints the exact required output.",
    check: null,
    compile: null,
    exec: (file, stdin) => runCmd("tsx", [file], { stdin }),
  },
  php: {
    label: "PHP",
    ext: ".php",
    bin: "php",
    promptHint: "Write a standalone PHP CLI script (`<?php ...`) that reads stdin (`stream_get_contents(STDIN)`) and prints the exact required output.",
    check: (file) => runCmd("php", ["-l", file]),
    compile: null,
    exec: (file, stdin) => runCmd("php", [file], { stdin }),
  },
  bash: {
    label: "Bash",
    ext: ".sh",
    bin: "bash",
    promptHint: "Write a standalone Bash script (standard POSIX tools / awk / sort allowed) that reads stdin and prints the exact required output.",
    check: (file) => runCmd("bash", ["-n", file]),
    compile: null,
    exec: (file, stdin) => runCmd("bash", [file], { stdin }),
  },
  zig: {
    label: "Zig",
    ext: ".zig",
    bin: "zig",
    promptHint: "Write a standalone Zig 0.14/0.15 program (`pub fn main() !void`) using stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out) => runCmd("zig", ["build-exe", file, "-O", "ReleaseFast", `-femit-bin=${out}`], { timeoutMs: 30000 }),
    exec: (bin, stdin) => runCmd(bin, [], { stdin }),
  },
  go: {
    label: "Go",
    ext: ".go",
    bin: "go",
    promptHint: "Write a standalone Go program (`package main`) using stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out) => runCmd("go", ["build", "-o", out, file], { timeoutMs: 30000 }),
    exec: (bin, stdin) => runCmd(bin, [], { stdin }),
  },
  rust: {
    label: "Rust",
    ext: ".rs",
    bin: "rustc",
    promptHint: "Write a standalone Rust program (`fn main()`) using std only (no external crates) that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out) => runCmd("rustc", ["--edition=2021", "-C", "opt-level=3", file, "-o", out], { timeoutMs: 30000 }),
    exec: (bin, stdin) => runCmd(bin, [], { stdin }),
  },
  ocaml: {
    label: "OCaml",
    ext: ".ml",
    bin: "ocamlopt",
    promptHint: "Write a standalone OCaml program using Stdlib only that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out) => runCmd("ocamlopt", ["-o", out, file], { timeoutMs: 30000 }),
    exec: (bin, stdin) => runCmd(bin, [], { stdin }),
  },
  rattle: {
    label: "Rattle",
    ext: ".rt",
    bin: "rattle",
    promptHint: "Write a standalone Rattle program that reads stdin and prints the exact required output.",
    check: (file) => runCmd("rattle", ["check", file]),
    compile: null,
    exec: (file, stdin) => runCmd("rattle", ["run", file], { stdin }),
  },
  blood: {
    label: "Blood",
    ext: ".bl",
    bin: "blood",
    promptHint: "Write a standalone Blood program that reads stdin and prints the exact required output.",
    check: (file) => runCmd("blood", ["check", file]),
    compile: null,
    exec: (file, stdin) => runCmd("blood", ["run", file], { stdin }),
  },
  ftlc: {
    label: "FTLC (C23)",
    ext: ".c",
    bin: "ftlc",
    promptHint: "Write a standalone C23 program (stdlib only) for FTLC that reads stdin and prints the exact required output.",
    check: null,
    compile: (file, out) => runCmd("ftlc", [file, "-o", out], { timeoutMs: 30000 }),
    exec: (bin, stdin) => runCmd(bin, [], { stdin }),
  },
};

export function detectAvailableLanguages() {
  const out = {};
  for (const [k, cfg] of Object.entries(LANGUAGES)) {
    out[k] = Boolean(which(cfg.bin));
  }
  return out;
}

export function evaluateCandidate(langKey, code, cases, { benchRuns = 5 } = {}) {
  const cfg = LANGUAGES[langKey];
  if (!cfg) throw new Error(`unknown language ${langKey}`);
  if (!which(cfg.bin)) {
    return { available: false, passed: false, error: `toolchain_missing:${cfg.bin}` };
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `ilobench2-${langKey}-`));
  try {
    const src = path.join(dir, `prog${cfg.ext}`);
    const bin = path.join(dir, "prog_bin");
    fs.writeFileSync(src, code);

    let checkRes = { ok: true, stdout: "", stderr: "", wallMs: 0 };
    if (cfg.check) {
      checkRes = cfg.check(src);
      if (!checkRes.ok) {
        return {
          available: true,
          static_ok: false,
          compile_ms: checkRes.wallMs,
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
      const comp = cfg.compile(src, bin);
      compileMs += comp.wallMs;
      if (!comp.ok) {
        return {
          available: true,
          static_ok: false,
          compile_ms: compileMs,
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
      const r = cfg.exec(target, tc.stdin);
      const ok = r.ok && r.stdout === tc.expected;
      results.push({ ok, actual: r.ok ? r.stdout : `ERR:${r.stderr || r.stdout}`, wallMs: r.wallMs });
    }
    const passed = results.every((r) => r.ok);
    let execMedianMs = null;
    if (passed && cases.length > 0 && benchRuns > 0) {
      const times = [];
      for (let i = 0; i < benchRuns; i++) {
        times.push(cfg.exec(target, cases[0].stdin).wallMs);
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

// Reproducible post-processing & native-backend benchmarking for iloBench v2.
//
// Usage:
//   node bench/ilobench_v2/reproduce.mjs tokens bench/results/ilobench_v2/matrix_agy_helium.jsonl
//   node bench/ilobench_v2/reproduce.mjs native --runs 9 --allow-unsafe-host-exec
//
// `tokens` computes exact o200k_base & cl100k_base source token counts (via tiktoken)
// and aggregates verified / first-pass / repairs / T5 / T6 / compile / exec medians.
// `native` (requires `--allow-unsafe-host-exec` or `ILOBENCH_ALLOW_UNSAFE_HOST_EXEC=1`
// inside an isolated container/VM) compiles the saved verified ilo / ilo_clear sources
// through `ilo build --rs` and `ilo build` (Cranelift AOT), plus saved Rust, Zig, Go,
// and Python sources, verifying exact stdout on every timed run.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { LANGUAGES, median, runCmd, which } from "./languages.mjs";
import { hydrateTasks } from "./run.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../..");
const RESULTS_DIR = path.join(REPO, "bench/results/ilobench_v2");
const ILO = process.env.ILO_BIN || "ilo";

function readJsonl(filePath) {
  return fs
    .readFileSync(filePath, "utf8")
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

function countExactTokens(codes) {
  const py = `
import json, sys, tiktoken
codes = json.load(sys.stdin)
e200 = tiktoken.get_encoding("o200k_base")
e100 = tiktoken.get_encoding("cl100k_base")
out = [{"o200k": len(e200.encode(c or "")), "cl100k": len(e100.encode(c or ""))} for c in codes]
print(json.dumps(out))
`;
  const payload = JSON.stringify(codes);
  const uv = which("uv");
  const candidates = [
    ...(uv ? [[uv, ["run", "--with", "tiktoken", "python3", "-c", py]]] : []),
    ["python3", ["-c", py]],
  ];
  for (const [cmd, args] of candidates) {
    const r = spawnSync(cmd, args, { input: payload, encoding: "utf8", timeout: 60000, maxBuffer: 8 * 1024 * 1024 });
    if (r.status === 0 && !r.error) {
      return JSON.parse(String(r.stdout || "[]").trim());
    }
  }
  throw new Error("Unable to run tiktoken (install tiktoken for python3 or install uv).");
}

function runTokensSummary(jsonlPath) {
  const rows = readJsonl(jsonlPath);
  const counts = countExactTokens(rows.map((r) => r.code || ""));
  const byGroup = new Map();
  rows.forEach((r, idx) => {
    const key = `${r.model} | ${r.language} | ${r.prompt_mode}`;
    if (!byGroup.has(key)) byGroup.set(key, []);
    byGroup.get(key).push({ ...r, ...counts[idx] });
  });
  const summary = [];
  for (const [group, items] of byGroup.entries()) {
    const verified = items.filter((x) => x.verified).length;
    const firstPass = items.filter((x) => x.verified && x.first_pass).length;
    const avg = (arr) => (arr.length ? Number((arr.reduce((a, b) => a + b, 0) / arr.length).toFixed(2)) : null);
    summary.push({
      group,
      n: items.length,
      verified: `${verified}/${items.length}`,
      first_pass: `${firstPass}/${items.length}`,
      avg_repairs: avg(items.map((x) => x.repairs)),
      med_o200k: median(items.map((x) => x.o200k)),
      med_cl100k: median(items.map((x) => x.cl100k)),
      avg_emit_t5: Math.round(avg(items.map((x) => x.tokens?.emitted || 0)) || 0),
      avg_reason_t6: Math.round(avg(items.map((x) => x.tokens?.reasoning || 0)) || 0),
      med_compile_ms: median(items.map((x) => x.compile_ms).filter((v) => v != null)),
      med_exec_ms: median(items.map((x) => x.exec_median_ms).filter((v) => v != null)),
    });
  }
  console.log(JSON.stringify(summary, null, 2));
}

function benchBinary(cmd, args, stdin, expected, cwd, runs, extraEnv = {}) {
  const times = [];
  for (let i = 0; i < runs; i++) {
    const r = runCmd(cmd, args, { stdin, cwd, env: extraEnv });
    if (!r.ok || r.stdout !== expected) {
      return { ok: false, error: `run ${i + 1}/${runs} failed: ${r.stderr || r.stdout}` };
    }
    times.push(r.wallMs);
  }
  return { ok: true, median_ms: Number(median(times).toFixed(2)) };
}

function runNativeBench({ runs, allowUnsafeHostExec }) {
  if (!Number.isInteger(runs) || runs < 1) {
    throw new Error(`Invalid --runs value: ${runs} (must be a positive integer).`);
  }
  if (!allowUnsafeHostExec) {
    throw new Error(
      "Native benchmarking executes compiled model-generated binaries on the host; pass --allow-unsafe-host-exec (or set ILOBENCH_ALLOW_UNSAFE_HOST_EXEC=1) inside an isolated container/VM.",
    );
  }
  const tasks = new Map(hydrateTasks().map((t) => [t.id, t]));
  const matrixRows = readJsonl(path.join(RESULTS_DIR, "matrix_agy_helium.jsonl"));
  const clearFullRows = readJsonl(path.join(RESULTS_DIR, "ilo_clear_fullspec_agy.jsonl"));
  const clearV2Path = path.join(RESULTS_DIR, "ilo_clear_fullspec_v2_agy.jsonl");
  const clearV2Rows = fs.existsSync(clearV2Path) ? readJsonl(clearV2Path) : [];
  const clearV3Path = path.join(RESULTS_DIR, "ilo_clear_v3_pipelines_agy.jsonl");
  const clearV3Rows = fs.existsSync(clearV3Path) ? readJsonl(clearV3Path) : [];
  const byTask = new Map();
  for (const r of [...matrixRows, ...clearFullRows, ...clearV2Rows, ...clearV3Rows]) {
    if (!r.verified || !r.code) continue;
    if (!byTask.has(r.task_id)) byTask.set(r.task_id, []);
    byTask.get(r.task_id).push(r);
  }

  const results = [];
  for (const [taskId, task] of tasks.entries()) {
    const tc = task.visible[0];
    const cands = byTask.get(taskId) || [];
    const row = {
      task_id: taskId,
      ilo_rs_ms: null,
      ilo_rs_kb: null,
      ilo_aot_ms: null,
      ilo_aot_kb: null,
      rust_ms: null,
      zig_ms: null,
      go_ms: null,
      python_ms: null,
    };

    // Compile all verified ilo / ilo_clear sources directly through `ilo build --rs`
    // and `ilo build` (Cranelift AOT), taking the fastest verified native binary per backend.
    const iloCands = cands.filter((c) => c.language === "ilo" || c.language === "ilo_clear");
    for (const cand of iloCands) {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), `ilobench2-native-${taskId}-`));
      try {
        const srcPath = path.join(dir, cand.language === "ilo_clear" ? "prog.iloc" : "prog.@");
        fs.writeFileSync(srcPath, cand.code);
        const rsBin = path.join(dir, "prog_rs");
        const rsComp = runCmd(ILO, ["build", "--rs", srcPath, "-o", rsBin], { cwd: dir, timeoutMs: 30000, isCompiler: true });
        if (rsComp.ok) {
          const b = benchBinary(rsBin, [], tc.stdin, tc.expected, dir, runs);
          if (b.ok && (row.ilo_rs_ms === null || b.median_ms < row.ilo_rs_ms)) {
            row.ilo_rs_ms = b.median_ms;
            row.ilo_rs_kb = Number((fs.statSync(rsBin).size / 1024).toFixed(1));
          }
        }
        const aotBin = path.join(dir, "prog_aot");
        const aotComp = runCmd(ILO, ["build", srcPath, "-o", aotBin], { cwd: dir, timeoutMs: 30000, isCompiler: true });
        if (aotComp.ok) {
          const b = benchBinary(aotBin, [], tc.stdin, tc.expected, dir, runs);
          if (b.ok && (row.ilo_aot_ms === null || b.median_ms < row.ilo_aot_ms)) {
            row.ilo_aot_ms = b.median_ms;
            row.ilo_aot_kb = Number((fs.statSync(aotBin).size / 1024).toFixed(1));
          }
        }
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }

    for (const lang of ["rust", "zig", "go", "python"]) {
      const cand = cands.find((c) => c.language === lang);
      const cfg = LANGUAGES[lang];
      if (!cand || !cfg || !which(cfg.bin)) continue;
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), `ilobench2-native-${lang}-${taskId}-`));
      try {
        const src = path.join(dir, `prog${cfg.ext}`);
        const bin = path.join(dir, "prog_bin");
        fs.writeFileSync(src, cand.code);
        let target = src;
        if (cfg.compile) {
          const comp = cfg.compile(src, bin, dir);
          if (!comp.ok) continue;
          target = bin;
        }
        const b = benchBinary(lang === "python" ? cfg.bin : target, lang === "python" ? ["-I", src] : [], tc.stdin, tc.expected, dir, runs);
        if (b.ok) row[`${lang}_ms`] = b.median_ms;
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }
    results.push(row);
  }
  console.log(JSON.stringify({ runs, domains: results }, null, 2));
}

const args = process.argv.slice(2);
const cmd = args.find((a) => !a.startsWith("-")) || "tokens";
const allowUnsafeHostExec =
  process.env.ILOBENCH_ALLOW_UNSAFE_HOST_EXEC === "1" ||
  args.includes("--allow-unsafe-host-exec");

if (cmd === "tokens") {
  const file = args.filter((a) => !a.startsWith("-"))[1] || path.join(RESULTS_DIR, "matrix_agy_helium.jsonl");
  runTokensSummary(file);
} else if (cmd === "native") {
  const runsIdx = args.indexOf("--runs");
  const runs = runsIdx !== -1 && args[runsIdx + 1] ? Number(args[runsIdx + 1]) : 9;
  runNativeBench({ runs, allowUnsafeHostExec });
} else {
  throw new Error(`Unknown command: ${cmd}. Use tokens <jsonl> or native [--runs N] [--allow-unsafe-host-exec].`);
}

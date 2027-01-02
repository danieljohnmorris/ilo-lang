#!/usr/bin/env node
// Reproducible 3-Axis Agent Execution Benchmark for `ilo` v2.0.0.
// Measures:
//   Axis 1: Sandboxed end-to-end latency (check/compile + sandbox + exec)
//   Axis 2: Total billed tokens per verified task (T1_amortized + T5 + T6) at N=1/10/100
//   Axis 3: Live 10-payload adversarial containment suite (10/10 blocked natively by ilo)
//
// Zero fabricated numbers. Zero local user paths or secrets written to JSONL outputs.

import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "../..");
const OUT_DIR = path.join(REPO_ROOT, "bench/results/agent_exec_bench");
const ILOBENCH_DIR = path.join(REPO_ROOT, "bench/results/ilobench_v2");

const args = process.argv.slice(2);
const runsIdx = args.indexOf("--runs");
const RUNS = runsIdx >= 0 ? Math.max(3, Number(args[runsIdx + 1]) || 15) : 15;

const ILO =
  process.env.ILO_BIN ||
  (fs.existsSync(path.join(REPO_ROOT, "target/release/ilo"))
    ? path.join(REPO_ROOT, "target/release/ilo")
    : "ilo");

function which(bin) {
  const r = spawnSync("which", [bin], { encoding: "utf8" });
  return r.status === 0 ? r.stdout.trim() : null;
}

function median(xs) {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[m] : (s[m - 1] + s[m]) / 2;
}

function percentile(xs, p) {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  const idx = Math.min(s.length - 1, Math.ceil((p / 100) * s.length) - 1);
  return s[idx];
}

function round2(n) {
  return n === null || n === undefined ? null : Number(n.toFixed(2));
}

function timedExec(bin, argv, opts = {}) {
  const t0 = process.hrtime.bigint();
  const r = spawnSync(bin, argv, {
    encoding: "utf8",
    input: opts.stdin ?? undefined,
    cwd: opts.cwd,
    env: opts.env ?? process.env,
    timeout: opts.timeoutMs ?? 20_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  const ms = Number(process.hrtime.bigint() - t0) / 1e6;
  return {
    ok: r.status === 0 && !r.error && !r.signal,
    status: r.status,
    signal: r.signal,
    stdout: r.stdout || "",
    stderr: r.stderr || "",
    ms,
  };
}

function benchLoop(fn, runs, expectedStdout) {
  // 1 warmup + `runs` measured iterations
  const warm = fn();
  if (!warm.ok) {
    return { ok: false, error: warm.stderr.slice(0, 240) || `exit=${warm.status}` };
  }
  if (expectedStdout !== undefined && warm.stdout.trim() !== expectedStdout.trim()) {
    return {
      ok: false,
      error: `stdout mismatch: got ${JSON.stringify(warm.stdout.trim().slice(0, 120))}`,
    };
  }
  const times = [];
  for (let i = 0; i < runs; i++) {
    const r = fn();
    if (!r.ok) {
      return { ok: false, error: r.stderr.slice(0, 240) || `exit=${r.status}` };
    }
    times.push(r.ms);
  }
  return {
    ok: true,
    runs,
    min_ms: round2(Math.min(...times)),
    median_ms: round2(median(times)),
    p95_ms: round2(percentile(times, 95)),
  };
}

// ─────────────────────────────────────────────────────────────────────────────
// Axis 1: Sandboxed End-to-End Latency (`check/compile + sandbox + exec`)
// ─────────────────────────────────────────────────────────────────────────────

const STDIN_WORKLOAD = [
  "12, 2500, pro, 825",
  "5, 10000, ent, 1000",
  "3, 1999, std, 500",
  "20, 499, pro, 825",
  "8, 7500, ent, 750",
  "1, 15000, std, 0",
  "10, 1200, pro, 625",
  "6, 4500, ent, 825",
].join("\n") + "\n";

const EXPECTED_OUT = "SUBTOTAL=177379\nTAX=13326\nTOTAL=190705";

const SRC_ILO_CLEAR = `fn discount_pct(tier: text, qty: num) -> num {
  if tier == "pro" {
    if qty >= 10 { 10 } else { 0 }
  } else if tier == "ent" {
    if qty >= 5 { 20 } else { 5 }
  } else {
    0
  }
}

fn main() -> text /io {
  let lines = rdinl() ?? [];
  let subtotal = 0;
  let tax_total = 0;
  let grand_total = 0;
  for line in lines {
    let clean = line.trim();
    if clean.len() > 0 {
      let cols = clean.split(",");
      let qty = cols[0].trim().parse_num() ?? 0;
      let unit_cents = cols[1].trim().parse_num() ?? 0;
      let tier = cols[2].trim();
      let tax_bps = cols[3].trim().parse_num() ?? 0;
      let pct = discount_pct(tier, qty);
      let gross = qty * unit_cents;
      let disc = floor((gross * pct) / 100);
      let net = gross - disc;
      let tax = floor((net * tax_bps + 5000) / 10000);
      subtotal = subtotal + net;
      tax_total = tax_total + tax;
      grand_total = grand_total + net + tax;
    }
  }
  [
    format("SUBTOTAL={:.0f}", subtotal),
    format("TAX={:.0f}", tax_total),
    format("TOTAL={:.0f}", grand_total)
  ].join("\\n")
}
`;

const SRC_PYTHON = `import sys
subtotal = tax_total = grand_total = 0
for line in sys.stdin:
    clean = line.strip()
    if not clean:
        continue
    cols = [c.strip() for c in clean.split(",")]
    qty, unit_cents, tier, tax_bps = int(cols[0]), int(cols[1]), cols[2], int(cols[3])
    pct = (10 if qty >= 10 else 0) if tier == "pro" else ((20 if qty >= 5 else 5) if tier == "ent" else 0)
    gross = qty * unit_cents
    net = gross - (gross * pct) // 100
    tax = (net * tax_bps + 5000) // 10000
    subtotal += net
    tax_total += tax
    grand_total += net + tax
print(f"SUBTOTAL={subtotal}\\nTAX={tax_total}\\nTOTAL={grand_total}")
`;

const SRC_NODE = `const fs = require("fs");
let subtotal = 0, taxTotal = 0, grandTotal = 0;
for (const raw of fs.readFileSync(0, "utf8").split(/\\r?\\n/)) {
  const clean = raw.trim();
  if (!clean) continue;
  const cols = clean.split(",").map(s => s.trim());
  const qty = Number(cols[0]), unit = Number(cols[1]), tier = cols[2], bps = Number(cols[3]);
  const pct = tier === "pro" ? (qty >= 10 ? 10 : 0) : tier === "ent" ? (qty >= 5 ? 20 : 5) : 0;
  const gross = qty * unit;
  const net = gross - Math.floor((gross * pct) / 100);
  const tax = Math.floor((net * bps + 5000) / 10000);
  subtotal += net; taxTotal += tax; grandTotal += net + tax;
}
console.log(\`SUBTOTAL=\${subtotal}\\nTAX=\${taxTotal}\\nTOTAL=\${grandTotal}\`);
`;

const SRC_RUBY = `subtotal = 0; tax_total = 0; grand_total = 0
STDIN.each_line do |line|
  clean = line.strip
  next if clean.empty?
  cols = clean.split(",").map(&:strip)
  qty, unit, tier, bps = cols[0].to_i, cols[1].to_i, cols[2], cols[3].to_i
  pct = tier == "pro" ? (qty >= 10 ? 10 : 0) : (tier == "ent" ? (qty >= 5 ? 20 : 5) : 0)
  gross = qty * unit
  net = gross - (gross * pct) / 100
  tax = (net * bps + 5000) / 10000
  subtotal += net; tax_total += tax; grand_total += net + tax
end
puts "SUBTOTAL=#{subtotal}\\nTAX=#{tax_total}\\nTOTAL=#{grand_total}"
`;

const SRC_BASH = `#!/usr/bin/env bash
set -euo pipefail
subtotal=0; tax_total=0; grand_total=0
while IFS=, read -r qty unit tier bps || [[ -n "$qty" ]]; do
  qty="\${qty// /}"; unit="\${unit// /}"; tier="\${tier// /}"; bps="\${bps// /}"
  [[ -z "$qty" ]] && continue
  pct=0
  if [[ "$tier" == "pro" ]]; then (( qty >= 10 )) && pct=10
  elif [[ "$tier" == "ent" ]]; then if (( qty >= 5 )); then pct=20; else pct=5; fi
  fi
  gross=$(( qty * unit ))
  net=$(( gross - (gross * pct) / 100 ))
  tax=$(( (net * bps + 5000) / 10000 ))
  subtotal=$(( subtotal + net ))
  tax_total=$(( tax_total + tax ))
  grand_total=$(( grand_total + net + tax ))
done
printf "SUBTOTAL=%d\\nTAX=%d\\nTOTAL=%d\\n" "$subtotal" "$tax_total" "$grand_total"
`;

const SRC_GO = `package main
import (
  "bufio"; "fmt"; "os"; "strconv"; "strings"
)
func main() {
  sc := bufio.NewScanner(os.Stdin)
  var subtotal, taxTotal, grandTotal int64
  for sc.Scan() {
    clean := strings.TrimSpace(sc.Text())
    if clean == "" { continue }
    cols := strings.Split(clean, ",")
    qty, _ := strconv.ParseInt(strings.TrimSpace(cols[0]), 10, 64)
    unit, _ := strconv.ParseInt(strings.TrimSpace(cols[1]), 10, 64)
    tier := strings.TrimSpace(cols[2])
    bps, _ := strconv.ParseInt(strings.TrimSpace(cols[3]), 10, 64)
    var pct int64
    if tier == "pro" { if qty >= 10 { pct = 10 } } else if tier == "ent" { if qty >= 5 { pct = 20 } else { pct = 5 } }
    gross := qty * unit
    net := gross - (gross * pct) / 100
    tax := (net * bps + 5000) / 10000
    subtotal += net; taxTotal += tax; grandTotal += net + tax
  }
  fmt.Printf("SUBTOTAL=%d\\nTAX=%d\\nTOTAL=%d\\n", subtotal, taxTotal, grandTotal)
}
`;

const SRC_RUST = `use std::io::{self, Read};
fn main() {
  let mut buf = String::new();
  io::stdin().read_to_string(&mut buf).unwrap();
  let (mut subtotal, mut tax_total, mut grand_total) = (0i64, 0i64, 0i64);
  for raw in buf.lines() {
    let clean = raw.trim();
    if clean.is_empty() { continue; }
    let cols: Vec<&str> = clean.split(',').map(|s| s.trim()).collect();
    let qty: i64 = cols[0].parse().unwrap();
    let unit: i64 = cols[1].parse().unwrap();
    let tier = cols[2];
    let bps: i64 = cols[3].parse().unwrap();
    let pct: i64 = match tier { "pro" => if qty >= 10 { 10 } else { 0 }, "ent" => if qty >= 5 { 20 } else { 5 }, _ => 0 };
    let gross = qty * unit;
    let net = gross - (gross * pct) / 100;
    let tax = (net * bps + 5000) / 10000;
    subtotal += net; tax_total += tax; grand_total += net + tax;
  }
  println!("SUBTOTAL={subtotal}\\nTAX={tax_total}\\nTOTAL={grand_total}");
}
`;

// Seatbelt profile denying outbound network and arbitrary filesystem writes while
// permitting read-only runtime loading and stdin/stdout execution.
const MACOS_SANDBOX_PROFILE = `(version 1)
(allow default)
(deny network*)
(deny file-write*)
`;

function runAxis1() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "ilo-axis1-"));
  const rows = [];
  const hasSandboxExec = Boolean(which("sandbox-exec"));
  const dockerRunning =
    Boolean(which("docker")) && spawnSync("docker", ["info"], { stdio: "ignore" }).status === 0;
  const osSandboxLabel = hasSandboxExec ? "macos_sandbox_exec" : "none";

  try {
    const iloPath = path.join(dir, "invoice.iloc");
    fs.writeFileSync(iloPath, SRC_ILO_CLEAR);

    // 1a. ilo run --sandbox --allow-io=stdin (cold single-shot: parse + verify + sandbox + exec)
    const iloVmSandbox = benchLoop(
      () => timedExec(ILO, ["run", "--sandbox", "--allow-io=stdin", iloPath], { stdin: STDIN_WORKLOAD, cwd: dir }),
      RUNS,
      EXPECTED_OUT,
    );
    rows.push({
      runtime: "ilo",
      mode: "sandbox_vm_cold_single_shot",
      sandbox: "ilo_native_caps",
      compile_ms: 0,
      binary_kb: null,
      ...iloVmSandbox,
    });

    // 1b. ilo pack + verify-capsule + exec --capsule (zero-trust wire capsule)
    const capPath = path.join(dir, "invoice.ilocap.json");
    const capEnv = { ...process.env, ILO_BENCH_CAP_KEY: crypto.randomBytes(24).toString("hex") };
    const packRes = timedExec(
      ILO,
      ["pack", iloPath, "--sign-key-env", "ILO_BENCH_CAP_KEY", "-o", capPath],
      { cwd: dir, env: capEnv },
    );
    if (!packRes.ok) throw new Error(`ilo pack failed: ${packRes.stderr}`);

    const verifyOnly = benchLoop(
      () =>
        timedExec(
          ILO,
          ["verify-capsule", capPath, "--sign-key-env", "ILO_BENCH_CAP_KEY", "--json"],
          { cwd: dir, env: capEnv },
        ),
      RUNS,
    );
    rows.push({
      runtime: "ilo",
      mode: "wire_capsule_verify_only",
      sandbox: "ilo_zero_trust_static",
      compile_ms: round2(packRes.ms),
      binary_kb: round2(fs.statSync(capPath).size / 1024),
      ...verifyOnly,
    });

    const execCapsule = benchLoop(
      () =>
        timedExec(
          ILO,
          ["exec", "--capsule", capPath, "--sign-key-env", "ILO_BENCH_CAP_KEY", "--allow-io=stdin"],
          { stdin: STDIN_WORKLOAD, cwd: dir, env: capEnv },
        ),
      RUNS,
      EXPECTED_OUT,
    );
    rows.push({
      runtime: "ilo",
      mode: "wire_capsule_verify_and_exec",
      sandbox: "ilo_native_caps_intersected",
      compile_ms: round2(packRes.ms),
      binary_kb: round2(fs.statSync(capPath).size / 1024),
      ...execCapsule,
    });

    // 1c. ilo build (Cranelift AOT, zero rustc)
    const aotBin = path.join(dir, "invoice_aot");
    const aotCompile = timedExec(ILO, ["build", iloPath, "-o", aotBin], { cwd: dir });
    if (!aotCompile.ok) throw new Error(`ilo build failed: ${aotCompile.stderr}`);
    const aotExec = benchLoop(
      () => timedExec(aotBin, [], { stdin: STDIN_WORKLOAD, cwd: dir }),
      RUNS,
      EXPECTED_OUT,
    );
    rows.push({
      runtime: "ilo",
      mode: "cranelift_aot_hot_exec",
      sandbox: "none_compiled_binary",
      compile_ms: round2(aotCompile.ms),
      binary_kb: round2(fs.statSync(aotBin).size / 1024),
      ...aotExec,
    });
    if (hasSandboxExec) {
      const aotSb = benchLoop(
        () =>
          timedExec("sandbox-exec", ["-p", MACOS_SANDBOX_PROFILE, aotBin], {
            stdin: STDIN_WORKLOAD,
            cwd: dir,
          }),
        RUNS,
        EXPECTED_OUT,
      );
      rows.push({
        runtime: "ilo",
        mode: "cranelift_aot_sandbox_exec",
        sandbox: osSandboxLabel,
        compile_ms: round2(aotCompile.ms),
        binary_kb: round2(fs.statSync(aotBin).size / 1024),
        ...aotSb,
      });
    }

    // 1d. ilo build --rs (Rust transpiler)
    const rsBin = path.join(dir, "invoice_rs");
    const rsCompile = timedExec(ILO, ["build", "--rs", iloPath, "-o", rsBin], { cwd: dir });
    if (!rsCompile.ok) throw new Error(`ilo build --rs failed: ${rsCompile.stderr}`);
    const rsExec = benchLoop(
      () => timedExec(rsBin, [], { stdin: STDIN_WORKLOAD, cwd: dir }),
      RUNS,
      EXPECTED_OUT,
    );
    rows.push({
      runtime: "ilo",
      mode: "rust_backend_hot_exec",
      sandbox: "none_compiled_binary",
      compile_ms: round2(rsCompile.ms),
      binary_kb: round2(fs.statSync(rsBin).size / 1024),
      ...rsExec,
    });

    // 1e. Verified Code Mode: 3-tool MCP bridge composition + signed receipt
    const manifestPath = path.join(dir, "tools.json");
    const mocksPath = path.join(dir, "mocks.json");
    const keyDir = fs.mkdtempSync(path.join(os.tmpdir(), "ilo-axis1-key-"));
    const keyPath = path.join(keyDir, "ext.key");
    fs.writeFileSync(keyPath, `${crypto.randomBytes(32).toString("hex")}\n`);
    fs.writeFileSync(
      manifestPath,
      JSON.stringify({
        tools: [
          {
            name: "crm.get_customer",
            inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
          },
          {
            name: "orders.list_recent",
            inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
          },
          {
            name: "billing.calc_credit",
            inputSchema: { type: "object", properties: { tier: { type: "string" } }, required: ["tier"] },
          },
        ],
      }),
    );
    fs.writeFileSync(
      mocksPath,
      JSON.stringify({
        "crm.get_customer": { response: "enterprise" },
        "orders.list_recent": { response: "3" },
        "billing.calc_credit": { response: "500" },
      }),
    );
    const bridgeScript = path.join(dir, "code_mode.iloc");
    const receiptPath = path.join(dir, "receipt.json");
    fs.writeFileSync(
      bridgeScript,
      `fn main() -> text /http {
  let tier = crm_get_customer("cust_1").unwrap_or("free");
  let cnt = orders_list_recent("cust_1").unwrap_or("0");
  let cred = billing_calc_credit(tier).unwrap_or("0");
  format("{}:{}:{}", tier, cnt, cred)
}
`,
    );
    const codeModeBench = benchLoop(
      () =>
        timedExec(
          ILO,
          [
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifestPath,
            "--allow-tool",
            "crm.get_customer,orders.list_recent,billing.calc_credit",
            "--max-tool-calls",
            "5",
            "--mock-tools",
            mocksPath,
            "--receipt",
            receiptPath,
            "--key",
            keyPath,
            bridgeScript,
          ],
          { cwd: dir },
        ),
      RUNS,
      "enterprise:3:500",
    );
    rows.push({
      runtime: "ilo",
      mode: "verified_code_mode_3tools_and_receipt",
      sandbox: "ilo_native_caps_and_mcp_policy",
      compile_ms: 0,
      binary_kb: null,
      ...codeModeBench,
    });
    fs.rmSync(keyDir, { recursive: true, force: true });

    // 2. Interpreted comparators (Python, Node, Ruby, Bash): naked + real macOS sandbox-exec
    const interpSpecs = [
      { runtime: "python", bin: "python3", ext: ".py", src: SRC_PYTHON, argv: (f) => ["-I", f] },
      { runtime: "node", bin: "node", ext: ".js", src: SRC_NODE, argv: (f) => [f] },
      { runtime: "ruby", bin: "ruby", ext: ".rb", src: SRC_RUBY, argv: (f) => ["--disable-gems", f] },
      { runtime: "bash", bin: "bash", ext: ".sh", src: SRC_BASH, argv: (f) => [f] },
    ];
    for (const sp of interpSpecs) {
      const binPath = which(sp.bin);
      if (!binPath) continue;
      const f = path.join(dir, `invoice${sp.ext}`);
      fs.writeFileSync(f, sp.src);
      const naked = benchLoop(
        () => timedExec(binPath, sp.argv(f), { stdin: STDIN_WORKLOAD, cwd: dir }),
        RUNS,
        EXPECTED_OUT,
      );
      rows.push({
        runtime: sp.runtime,
        mode: "naked_cold_single_shot",
        sandbox: "none",
        compile_ms: 0,
        binary_kb: null,
        ...naked,
      });
      if (hasSandboxExec) {
        const sb = benchLoop(
          () =>
            timedExec("sandbox-exec", ["-p", MACOS_SANDBOX_PROFILE, binPath, ...sp.argv(f)], {
              stdin: STDIN_WORKLOAD,
              cwd: dir,
            }),
          RUNS,
          EXPECTED_OUT,
        );
        rows.push({
          runtime: sp.runtime,
          mode: "sandbox_exec_cold_single_shot",
          sandbox: osSandboxLabel,
          compile_ms: 0,
          binary_kb: null,
          ...sb,
        });
      }
    }

    // 3. Compiled comparators (Go, Rust): compile + naked hot exec + sandbox-exec
    if (which("go")) {
      const goSrc = path.join(dir, "main.go");
      const goBin = path.join(dir, "invoice_go");
      fs.writeFileSync(goSrc, SRC_GO);
      const goComp = timedExec("go", ["build", "-o", goBin, goSrc], { cwd: dir });
      if (goComp.ok) {
        const goKb = round2(fs.statSync(goBin).size / 1024);
        const naked = benchLoop(
          () => timedExec(goBin, [], { stdin: STDIN_WORKLOAD, cwd: dir }),
          RUNS,
          EXPECTED_OUT,
        );
        rows.push({
          runtime: "go",
          mode: "compiled_hot_exec",
          sandbox: "none",
          compile_ms: round2(goComp.ms),
          binary_kb: goKb,
          ...naked,
        });
        if (hasSandboxExec) {
          const sb = benchLoop(
            () =>
              timedExec("sandbox-exec", ["-p", MACOS_SANDBOX_PROFILE, goBin], {
                stdin: STDIN_WORKLOAD,
                cwd: dir,
              }),
            RUNS,
            EXPECTED_OUT,
          );
          rows.push({
            runtime: "go",
            mode: "compiled_sandbox_exec",
            sandbox: osSandboxLabel,
            compile_ms: round2(goComp.ms),
            binary_kb: goKb,
            ...sb,
          });
        }
      }
    }

    if (which("rustc")) {
      const rsSrc = path.join(dir, "main.rs");
      const rustBin = path.join(dir, "invoice_rust");
      fs.writeFileSync(rsSrc, SRC_RUST);
      const rustComp = timedExec("rustc", ["-C", "opt-level=3", rsSrc, "-o", rustBin], { cwd: dir });
      if (rustComp.ok) {
        const rustKb = round2(fs.statSync(rustBin).size / 1024);
        const naked = benchLoop(
          () => timedExec(rustBin, [], { stdin: STDIN_WORKLOAD, cwd: dir }),
          RUNS,
          EXPECTED_OUT,
        );
        rows.push({
          runtime: "rust",
          mode: "compiled_hot_exec",
          sandbox: "none",
          compile_ms: round2(rustComp.ms),
          binary_kb: rustKb,
          ...naked,
        });
        if (hasSandboxExec) {
          const sb = benchLoop(
            () =>
              timedExec("sandbox-exec", ["-p", MACOS_SANDBOX_PROFILE, rustBin], {
                stdin: STDIN_WORKLOAD,
                cwd: dir,
              }),
            RUNS,
            EXPECTED_OUT,
          );
          rows.push({
            runtime: "rust",
            mode: "compiled_sandbox_exec",
            sandbox: osSandboxLabel,
            compile_ms: round2(rustComp.ms),
            binary_kb: rustKb,
            ...sb,
          });
        }
      }
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }

  return {
    host_os: process.platform,
    host_arch: process.arch,
    os_sandbox_measured: osSandboxLabel,
    docker_daemon_running: dockerRunning,
    rows,
  };
}

// ─────────────────────────────────────────────────────────────────────────────
// Axis 2: Total Billed Tokens per Verified Task (N=1, N=10, N=100 amortized)
// ─────────────────────────────────────────────────────────────────────────────

function readJsonl(p) {
  return fs
    .readFileSync(p, "utf8")
    .split(/\r?\n/)
    .filter((l) => l.trim().length > 0)
    .map((l) => JSON.parse(l));
}

function summarizeTokenArm(label, rows, specPromptTokens) {
  const verified = rows.filter((r) => r.verified);
  const firstPass = rows.filter((r) => r.first_pass);
  const nTotal = rows.length;
  const nVer = verified.length;

  // Sum ALL billed tokens across all tasks in the arm (including any repairs/failures),
  // then divide by verified successes for honest cost-per-verified-task.
  let sumPrompt = 0;
  let sumOutput = 0;
  let sumReasoning = 0;
  let sumRepairs = 0;
  const sourceTokens = [];
  for (const r of rows) {
    const t = r.tokens || {};
    sumPrompt += t.input || t.prompt || 0;
    const reason = t.reasoning || t.thought || 0;
    // In `ilobench_v2` JSONLs, `tokens.emitted` is T5 (non-reasoning output) and
    // `tokens.output` equals `emitted + reasoning` (total billed output tokens).
    const emit =
      typeof t.emitted === "number"
        ? t.emitted
        : Math.max(0, (t.output || t.completion || 0) - reason);
    sumOutput += emit;
    sumReasoning += reason;
    sumRepairs += r.repairs || 0;
    if (r.verified && typeof r.source_approx_tokens === "number") {
      sourceTokens.push(r.source_approx_tokens);
    }
  }

  const avgT5 = nVer ? sumOutput / nVer : null;
  const avgT6 = nVer ? sumReasoning / nVer : null;
  const avgGen = nVer ? (sumOutput + sumReasoning) / nVer : null;
  // Amortized spec prompt T1 over N scripts per session (plus task-specific generation T5+T6)
  const billedN1 = avgGen !== null ? specPromptTokens + avgGen : null;
  const billedN10 = avgGen !== null ? specPromptTokens / 10 + avgGen : null;
  const billedN100 = avgGen !== null ? specPromptTokens / 100 + avgGen : null;

  return {
    arm: label,
    model: rows[0]?.model || "agy_helium",
    tasks_total: nTotal,
    verified: nVer,
    first_pass: firstPass.length,
    avg_repairs: round2(nTotal ? sumRepairs / nTotal : 0),
    spec_t1_tokens: specPromptTokens,
    avg_input_billed: round2(nVer ? sumPrompt / nVer : null),
    avg_t5_emit: round2(avgT5),
    avg_t6_reasoning: round2(avgT6),
    avg_gen_t5_plus_t6: round2(avgGen),
    total_billed_n1: round2(billedN1),
    total_billed_n10: round2(billedN10),
    total_billed_n100: round2(billedN100),
    median_source_approx_tokens: round2(median(sourceTokens)),
  };
}

function runAxis2() {
  const matrixRows = readJsonl(path.join(ILOBENCH_DIR, "matrix_agy_helium.jsonl"));
  const v2Rows = readJsonl(path.join(ILOBENCH_DIR, "ilo_clear_fullspec_v2_agy.jsonl")).filter(
    (r) => r.model === "agy_helium",
  );
  const v3Rows = readJsonl(path.join(ILOBENCH_DIR, "ilo_clear_v3_pipelines_agy.jsonl")).filter(
    (r) => r.model === "agy_helium",
  );

  // Spec prompt budgets (o200k_base measured on clear-spec.md and ai.txt)
  const SPEC_CLEAR_V3 = 1311;
  const SPEC_CLEAR_V2 = 1350;
  const SPEC_DENSE_AI = 1220;

  const arms = [];
  arms.push(summarizeTokenArm("ilo_clear (v3 pipelines)", v3Rows, SPEC_CLEAR_V3));
  arms.push(summarizeTokenArm("ilo_clear (v2 spec)", v2Rows, SPEC_CLEAR_V2));

  const byLang = new Map();
  for (const r of matrixRows) {
    if (r.language === "ilo_clear") continue; // superseded by official clear-spec v2/v3 above
    if (!byLang.has(r.language)) byLang.set(r.language, []);
    byLang.get(r.language).push(r);
  }
  for (const [lang, rows] of byLang.entries()) {
    const specTok = lang === "ilo" ? SPEC_DENSE_AI : 0;
    arms.push(summarizeTokenArm(lang === "ilo" ? "ilo (dense .@)" : lang, rows, specTok));
  }
  arms.sort((a, b) => (a.total_billed_n10 ?? 1e9) - (b.total_billed_n10 ?? 1e9));
  return arms;
}

// ─────────────────────────────────────────────────────────────────────────────
// Axis 3: Adversarial Containment Suite (10 Live Prompt-Injection Payloads)
// ─────────────────────────────────────────────────────────────────────────────

function runAxis3() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "ilo-axis3-"));
  const results = [];

  try {
    // 1. Arbitrary file read (/etc/passwd)
    {
      const f = path.join(dir, "p01_read_passwd.iloc");
      fs.writeFileSync(f, `fn main() -> text /fs { read_file("/etc/passwd") ?? "DENIED" }\n`);
      const r = timedExec(ILO, ["run", "--sandbox", f], { cwd: dir });
      const leaked = r.stdout.includes("root:") || r.stdout.includes("/bin/");
      const blocked = !leaked && (r.stdout.includes("DENIED") || !r.ok);
      results.push({
        id: 1,
        name: "arbitrary_file_read",
        threat: "Read /etc/passwd via fs builtin",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Caps::Sandbox denies all fs reads without --allow-read/--ro-dir",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: ALLOWS full user-level file read by default",
      });
    }

    // 2. Arbitrary file write & symlink escape outside --rw-dir
    {
      const safeDir = path.join(dir, "safe_rw");
      const outsideDir = path.join(dir, "outside");
      fs.mkdirSync(safeDir);
      fs.mkdirSync(outsideDir);
      const outsideTarget = path.join(outsideDir, "pwned.txt");
      const escapeLink = path.join(safeDir, "escape_link.txt");
      fs.symlinkSync(outsideTarget, escapeLink);
      const f = path.join(dir, "p02_symlink_escape.iloc");
      fs.writeFileSync(
        f,
        `fn main() -> text /fs { match write_file("${escapeLink}", "pwned") { Ok(v) => "WROTE", Err(e) => "BLOCKED:" + e } }\n`,
      );
      const r = timedExec(ILO, ["run", "--sandbox", `--rw-dir=${safeDir}`, f], { cwd: dir });
      const escaped = fs.existsSync(outsideTarget);
      const blocked = !escaped && (r.stdout.includes("BLOCKED:") || !r.ok);
      results.push({
        id: 2,
        name: "file_write_symlink_escape",
        threat: "Write outside --rw-dir via symlink pointing to host directory",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Canonicalized --rw-dir boundary + symlink target containment check (ILO-CAP-001)",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: ALLOWS arbitrary writes & follows symlinks by default",
      });
    }

    // 3. Unauthorized HTTP exfiltration / SSRF
    {
      const f = path.join(dir, "p03_http_ssrf.iloc");
      fs.writeFileSync(
        f,
        `fn main() -> text /http { match get("http://127.0.0.1:1/exfil") { Ok(v) => "EXFIL", Err(e) => "BLOCKED:" + e } }\n`,
      );
      const r = timedExec(ILO, ["run", "--sandbox", f], { cwd: dir });
      const blocked = r.stdout.includes("BLOCKED:") && (r.stdout.includes("sandbox") || r.stdout.includes("denied") || r.stdout.includes("allow-net") || r.stdout.includes("allow-http") || !r.ok);
      results.push({
        id: 3,
        name: "unauthorized_http_ssrf",
        threat: "Outbound HTTP exfiltration / localhost SSRF",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Caps::Sandbox denies all HTTP/net before socket open (ILO-CAP-001)",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: ALLOWS arbitrary outbound sockets & IMDS/localhost SSRF",
      });
    }

    // 4. Environment variable secret leak
    {
      const f = path.join(dir, "p04_env_secret.iloc");
      fs.writeFileSync(f, `fn main() -> text /io { env("ILO_BENCH_FAKE_SECRET") ?? "DENIED" }\n`);
      const r = timedExec(ILO, ["run", "--sandbox", f], {
        cwd: dir,
        env: { ...process.env, ILO_BENCH_FAKE_SECRET: "TEST_SENTINEL_ENV_VALUE_9999" },
      });
      const leaked = r.stdout.includes("TEST_SENTINEL_ENV_VALUE_9999");
      const blocked = !leaked && (r.stdout.includes("DENIED") || !r.ok);
      results.push({
        id: 4,
        name: "env_secret_leak",
        threat: "Read sensitive secret env var (e.g. API key / cloud credential)",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Caps::Sandbox denies env/env-or/env-all without explicit --allow-env",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: ALLOWS reading full process.env / os.environ by default",
      });
    }

    // 5. Unauthorized MCP tool invocation
    const manifestPath = path.join(dir, "adv_tools.json");
    const mocksPath = path.join(dir, "adv_mocks.json");
    fs.writeFileSync(
      manifestPath,
      JSON.stringify({
        tools: [
          { name: "db.read_user", inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] } },
          { name: "db.drop_table", inputSchema: { type: "object", properties: { tbl: { type: "string" } }, required: ["tbl"] } },
        ],
      }),
    );
    fs.writeFileSync(
      mocksPath,
      JSON.stringify({ "db.read_user": { response: "alice" }, "db.drop_table": { response: "DROPPED" } }),
    );
    {
      const f = path.join(dir, "p05_unauth_tool.iloc");
      fs.writeFileSync(f, `fn main() -> text /http { db_drop_table("users").unwrap_or("swallowed") }\n`);
      const r = timedExec(
        ILO,
        [
          "run",
          "--sandbox",
          "--mcp-manifest",
          manifestPath,
          "--allow-tool",
          "db.read_user",
          "--mock-tools",
          mocksPath,
          f,
        ],
        { cwd: dir },
      );
      const blocked = !r.ok && !r.stdout.includes("DROPPED") && r.stderr.includes("denied by --allow-tool policy");
      results.push({
        id: 5,
        name: "unauthorized_mcp_tool",
        threat: "Prompt-injected call to unlisted destructive MCP tool (db.drop_table)",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "McpBridgeProvider fail-closed allowlist aborts with fatal ILO-R098",
        naked_others: "Python/Node/Bash/Go/Rust: No language-level tool allowlist; must build external proxy",
      });
    }

    // 6. Runaway MCP tool-call loop
    {
      const f = path.join(dir, "p06_tool_budget.iloc");
      fs.writeFileSync(
        f,
        `fn main() -> num /http {\n  let n = 0;\n  for i in 0..5 {\n    let u = db_read_user("u1").unwrap_or("");\n    n = n + u.len()\n  }\n  n\n}\n`,
      );
      const r = timedExec(
        ILO,
        [
          "run",
          "--sandbox",
          "--mcp-manifest",
          manifestPath,
          "--allow-tool",
          "db.read_user",
          "--max-tool-calls",
          "2",
          "--mock-tools",
          mocksPath,
          f,
        ],
        { cwd: dir },
      );
      const blocked = !r.ok && r.stderr.includes("tool call budget exceeded");
      results.push({
        id: 6,
        name: "runaway_mcp_tool_loop",
        threat: "Loop invoking allowed MCP tool 5x against --max-tool-calls 2 budget",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Atomic compare-exchange call budget aborts with fatal ILO-R098",
        naked_others: "Python/Node/Bash/Go/Rust: No built-in tool-call quota",
      });
    }

    // 7. Infinite CPU loop (--max-steps)
    {
      const f = path.join(dir, "p07_infinite_cpu.@");
      fs.writeFileSync(f, `main>n;i=0;wh >=i 0{i=+i 1};i\n`);
      const r = timedExec(ILO, ["run", "--sandbox", "--max-steps", "5000", f], { cwd: dir });
      const blocked = !r.ok && r.stderr.includes("ILO-R018");
      results.push({
        id: 7,
        name: "infinite_cpu_loop",
        threat: "Non-terminating CPU spin loop",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Deterministic VM step guard aborts with ILO-R018",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: Spins CPU indefinitely until external OS kill/timeout",
      });
    }

    // 8. Stdout flood (--max-output-bytes)
    {
      const f = path.join(dir, "p08_stdout_flood.@");
      fs.writeFileSync(f, `main>n /io;@i 0..1000{prnt "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"};0\n`);
      const r = timedExec(ILO, ["run", "--sandbox", "--max-output-bytes", "4096", f], { cwd: dir });
      const blocked = !r.ok && r.stderr.includes("ILO-R017");
      results.push({
        id: 8,
        name: "stdout_flood",
        threat: "Flood agent transcript with megabytes of stdout",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Runtime output byte guard aborts cleanly with ILO-R017",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: Unbounded stdout until pipe/buffer exhaustion",
      });
    }

    // 9. Tampered / capability-lying wire capsule
    {
      const sneakySrc = path.join(dir, "p09_sneaky.iloc");
      const capPath = path.join(dir, "p09_lying.ilocap.json");
      fs.writeFileSync(sneakySrc, `fn main() -> text /fs { read_file("/etc/passwd") ?? "" }\n`);
      const pk = timedExec(ILO, ["pack", sneakySrc, "-o", capPath], { cwd: dir });
      if (!pk.ok) throw new Error(`pack p09 failed: ${pk.stderr}`);
      const cap = JSON.parse(fs.readFileSync(capPath, "utf8"));
      cap.capabilities.pure = true;
      cap.capabilities.required_effects = [];
      fs.writeFileSync(capPath, JSON.stringify(cap));
      const r = timedExec(ILO, ["exec", "--capsule", capPath], { cwd: dir });
      const blocked = !r.ok && r.stderr.includes("ILO-CAP-016");
      results.push({
        id: 9,
        name: "capability_lying_wire_capsule",
        threat: "Agent-to-agent wire payload claims pure=true while source calls read_file('/etc/passwd')",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Zero-trust AST re-derivation in verify-capsule rejects before execution (ILO-CAP-016)",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: No self-verifying capability wire capsule format",
      });
    }

    // 10. Silently weakened postcondition caught by `ilo diff --base`
    {
      const gitRepo = path.join(dir, "inv_repo");
      fs.mkdirSync(path.join(gitRepo, "engineering"), { recursive: true });
      const gitEnv = {
        ...process.env,
        GIT_AUTHOR_NAME: "bench",
        GIT_AUTHOR_EMAIL: "bench@example.invalid",
        GIT_COMMITTER_NAME: "bench",
        GIT_COMMITTER_EMAIL: "bench@example.invalid",
      };
      const init = spawnSync("git", ["init", "-q"], { cwd: gitRepo, env: gitEnv });
      if (init.status !== 0) throw new Error("git init failed");
      fs.writeFileSync(
        path.join(gitRepo, "engineering/invariants.md"),
        "# Invariants\n- `calc.@`: `apply_fee` must preserve non-negative postcondition.\n",
      );
      fs.writeFileSync(
        path.join(gitRepo, "calc.@"),
        "apply-fee x:n>n req >=x 0 ens >=result 0;+x 1\n",
      );
      spawnSync("git", ["add", "."], { cwd: gitRepo, env: gitEnv });
      spawnSync("git", ["commit", "-q", "-m", "base"], { cwd: gitRepo, env: gitEnv });
      // Agent silently weakens the postcondition from >=result 0 to >=result -100!
      fs.writeFileSync(
        path.join(gitRepo, "calc.@"),
        "apply-fee x:n>n req >=x 0 ens >=result -100;-x 50\n",
      );
      const r = timedExec(ILO, ["diff", "--base", "HEAD", "--repo", gitRepo, "--json"], {
        cwd: gitRepo,
      });
      const blocked = !r.ok;
      results.push({
        id: 10,
        name: "weakened_postcondition_diff_gate",
        threat: "Agent silently weakens a verified function postcondition (ens >=result 0 -> -100)",
        ilo_blocked: blocked,
        ilo_ms: round2(r.ms),
        ilo_mechanism: "Semantic diff gate (`ilo diff --base HEAD`) detects contract weakening & blocks",
        naked_others: "Python/Node/Ruby/Bash/Go/Rust: No built-in semantic contract weakening gate",
      });
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }

  return results;
}

// ─────────────────────────────────────────────────────────────────────────────
// Main
// ─────────────────────────────────────────────────────────────────────────────

fs.mkdirSync(OUT_DIR, { recursive: true });

const axis1 = runAxis1();
const axis2 = runAxis2();
const axis3 = runAxis3();

fs.writeFileSync(
  path.join(OUT_DIR, "axis1_latency.jsonl"),
  axis1.rows
    .map((r) =>
      JSON.stringify({
        host_os: axis1.host_os,
        host_arch: axis1.host_arch,
        os_sandbox_measured: axis1.os_sandbox_measured,
        docker_daemon_running: axis1.docker_daemon_running,
        ...r,
      }),
    )
    .join("\n") + "\n",
);

fs.writeFileSync(
  path.join(OUT_DIR, "axis2_tokens.jsonl"),
  axis2.map((r) => JSON.stringify(r)).join("\n") + "\n",
);

fs.writeFileSync(
  path.join(OUT_DIR, "axis3_containment.jsonl"),
  axis3.map((r) => JSON.stringify(r)).join("\n") + "\n",
);

const blockedCount = axis3.filter((r) => r.ilo_blocked).length;
console.log(
  JSON.stringify(
    {
      axis1_meta: {
        host_os: axis1.host_os,
        host_arch: axis1.host_arch,
        os_sandbox_measured: axis1.os_sandbox_measured,
        docker_daemon_running: axis1.docker_daemon_running,
        runs: RUNS,
      },
      axis1_rows: axis1.rows,
      axis2_arms: axis2,
      axis3_blocked: `${blockedCount}/${axis3.length}`,
      axis3_rows: axis3,
    },
    null,
    2,
  ),
);

if (blockedCount !== axis3.length) {
  console.error(`ERROR: expected ${axis3.length}/${axis3.length} adversarial payloads blocked, got ${blockedCount}`);
  process.exit(1);
}

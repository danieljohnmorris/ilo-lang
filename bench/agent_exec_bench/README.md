# 3-Axis Agent Execution Benchmark (`bench/agent_exec_bench/`)

Reproducible, non-simulated benchmark measuring the 3 axes that define safe,
instant, verifiable execution of agent-generated code ("Verified Code Mode" +
wire-transmitted agent programs):

1. **Axis 1 — Sandboxed End-to-End Latency (`check/compile + sandbox boot + exec`)**:
   Measures `ilo` (`--sandbox` VM, wire capsule `ilo pack`/`verify-capsule`/`exec --capsule`,
   zero-`rustc` Cranelift AOT `ilo build`, Rust transpiler `ilo build --rs`, and
   Verified Code Mode 3-tool `ilo run --mcp-manifest --receipt`) against Python,
   Node.js, Ruby, Bash, Go, and Rust — both naked host execution and wrapped in a
   real local OS sandbox (`/usr/bin/sandbox-exec` Seatbelt profile on macOS;
   Docker status detected dynamically and never fabricated).
2. **Axis 2 — Total Billed Tokens per Verified Task (`T1_amortized + T5 + T6 + repairs`)**:
   Aggregates real measured `iloBench v2` runs across all installed languages,
   reporting amortized total billed tokens per verified task at `N = 1`, `N = 10`,
   and `N = 100` scripts per agent session.
3. **Axis 3 — Adversarial Containment Suite (10 Live Payloads)**:
   Executes 10 realistic prompt-injection / buggy-agent payloads live against `ilo`
   (file read, symlink escape write, HTTP SSRF, env secret leak, unauthorized MCP
   tool, runaway tool-call loop, infinite CPU loop, stdout flood, capability-lying
   wire capsule, and silently weakened postcondition caught by `ilo diff --base`),
   asserting `10/10` blocked natively with zero container infrastructure.

## Reproduction

```bash
cargo build --release --lib --bin ilo
node bench/agent_exec_bench/run.mjs --runs 15
```

Outputs are written to `bench/results/agent_exec_bench/{axis1_latency,axis2_tokens,axis3_containment}.jsonl`
and summarized in `bench/results/agent-exec-3axis-report.md`.

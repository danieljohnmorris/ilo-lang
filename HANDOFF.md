# ilo v2.0.0 Handoff

Updated: 2027-01-02
Active repo: `/Users/dan/code/future-of-agents/ilo-v26.13-work` (`main`, clean worktree)
Untouched checkout: `/Users/dan/code/future-of-agents/ilo` (`experiment/compact-spec` @ `69565d44`, 54 uncommitted files — left untouched; `bench/JOURNEY.md` and `bench/MANIFESTO-METRIC.md` are already present in `ilo-v26.13-work/bench/`).
Local benchmark comparator (NOT pushed): `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/`

## Merged PRs

- **PR #835 (`7073ae21`)**: `feat(phase4): add opt-in ilo prove (SMT-LIB2 + Z3 hybrid + counterexamples + MCP)`
- **PR #836 (`157ff809`)**: `feat(phase3a): bijective ilo-clear <-> ilo-dense dual-view on v2.0.0`
- **PR #837 (`86151a8d`)**: `feat(tier-a): structured diagnostics, FixSafety, auto-compact JSON, vacuity/ledger, semantic diff, graph hashes & ilo_speculative_check`
- **PR #838 (`f1609ea0`)**: `feat(tier-b): ilo facts --json static witness export and unified compact JSON envelopes`
- **PR #839 (`3f2fbcb9`)**: `feat(phase1): wire --compact/--no-compact into ilo fix --json`
- **PR #840 (`5a0bee22`)**: `feat(phase1): emit schemaVersion: 1 envelope on stdout for ilo check --json`
- **PR #841 (`ecb835e6`)**: `feat(phase2): add RAII-scoped EffectMocks module for deterministic shadow test mocking`
- **PR #842 (`3287e756`)**: `feat(phase1): wire effect_mock hooks into /fs, /http, /time, and /rand builtins`
- **PR #843 (`8f7e7762`)**: `fix(test): serialize GITHUB_TOKEN env var tests in pkg.rs to fix CI race`
- **PR #844 (`3191c111`)**: `feat: add prnt-u32-le builtin for raw little-endian u32 stdout`
- **PR #845 (`9afbfc0e`)**: `fix(vm): enable prnt-u32-le in VM, Cranelift JIT, and AOT via tree-bridge`
- **PR #846 (`003c82e7`)**: `feat(phase1): add // floor-div, top-level val scalar constants, and within builtin`
- **PR #847 (`2794ee95`)**: `feat(phase2): Rust transpiler backend (--rs/--emit-rs) and native buffered OP_PRNT_U32_LE` (plus Cranelift `within` fusion fix)
- **PR #848 (`7bb03736`)**: `docs(bench): record Phase 3 emery-cars local benchmark results and update HANDOFF`
- **PR #849 (`f9b8ed50`)**: `perf(cranelift): inline native math IR, flow-sensitive typing, and leaf inlining`
- **PR #850 (`aef2bda9`)**: `feat(rust-backend): add i64 specialization, prnt-u32-le fusion, and general types/HOFs` (interval-bounded `i64` specialization using `i128` analysis, zero-alloc row-buffer fusion, records/Option/Result/Match/Maps/text+list+fs builtins/HOF closures, runtime `O_NOFOLLOW` fs capability gating)
- **PR #851 (`3174b8d4`)**: `docs(bench): record PR #849/#850 speedup benchmarks and update HANDOFF`
- **PR #852 (`3034e80a`)**: `fix(parser,verify,diag): resolve Exp J authoring traps (builtin shadowing, =name slips, infix &/|, nested ?h)`
- **PR #853 (`7e471898`)**: `chore: remove stale Zero v1 compat files and doc references`
- **PR #854 (`f49a756f`)**: `feat(rust-backend,fmt): add rdin/rdinl/slc/fmt2/default-on-err to --rs and fix dense call-arg parens`
- **PR #855 (`36bc7dbb`)**: `feat(clear,fmt,rust-backend): expose ilo -ai --clear, fix dense fmt, and support untyped brace lambdas + flat in --rs`
- **PR #856 (`84ef9405`)**: `docs(bench): add iloBench v2 harness, results report, and update HANDOFF`
- **PR #857 (`b6ac4915`)**: `feat(clear,aot): support direct .iloc build, fix dense closure fmt, fix AOT List/sum parity, and dead-strip fast AOT linking`
- **PR #858 (`c919c960`)**: `feat(vm,cranelift): native OP_RDIN/OP_RDINL/OP_DEFAULT_ON_ERR/OP_FMT and v2 multi-model & AOT benchmarks`
- **PR #859 (`98880e79`)**: `feat(clear,fmt): method-chaining pipelines, unified ?? coalescing, trimmed clear-spec.md (1,311 tokens), and v3 iloBench v2 results`
- **PR #860 (`24d727f1`)**: `feat(mcp-bridge): Verified Code Mode CLI (ilo mcp-bridge stub, --mcp-manifest, fail-closed --allow-tool, --max-tool-calls, deterministic mocks, live stdio JSON-RPC 2.0, and secret-scrubbed HMAC receipts)`
- **PR #863 (`2d12774b`)**: `feat(capsule): first-class verifiable wire capsules (ilo pack, ilo verify-capsule, ilo exec --capsule, lossless roundtrip dense canonicalization, anti-lie AST capability re-derivation, least-privilege cap intersection)`
- **PR #864 (`ba95b8bd`)**: `feat(aot,rs): native Cranelift HOF closure trampolines (zero AST blob), native mget-or, and --rs fmt/sort_by`
- **Phase 5 (`feat/agent-exec-3axis-bench`)**: 3-Axis Agent Execution Benchmark (`bench/agent_exec_bench/` + `bench/results/agent-exec-3axis-report.md`) + dangling-symlink `--rw-dir` containment hardening in `src/caps.rs`

## Benchmarks

- **Sculpted Voxel-Car (`emery-cars` local comparison)** — full report in `bench/results/emery-cars-local-comparison.md`:
  - **Tokens (`emery-cars/count.py` rules)**: `ilo/car.@` = **`2,465 o200k_base`** (`2,449 cl100k_base`, 104 code lines) — decisively beats Emery (`2,887` mean / `2,954` `car1`), Ruby (`3,211` / `3,227`), Rattle (`3,734`), Blood (`3,740`), and Rust (`3,873` / `4,028`) with byte-identical `885,248`-byte sculpted supercar geometry (`sha256=e2f41573e993ec7a...`).
  - **Runtime (`n=15` interleaved, same host — post-PR #857 dead-strip + framework-free AOT link)**:
    - `ilo build --rs`: **`4.36 ms` min / `4.54 ms` med** (`443 KB` binary; beats hand-written Rust `4.62 ms`, matches Emery `4.15 ms`; prior warm run `3.84 ms` med / `0.97×` Emery).
    - `ilo build` (Cranelift AOT, zero `rustc`): **`10.09 ms` min / `10.51 ms` med** (`665 KB` binary — **21× smaller** than `13.9 MB`; `2.53×` Emery, **4.3× faster than Ruby `45.37 ms`**).
    - `ilo run --jit`: **`39.11 ms` min / `40.50 ms` med** (`0.89×` Ruby `45.37 ms`).
    - `ilo run` (VM): **`174.90 ms` min / `176.98 ms` med** (`3.90×` Ruby).
  - **Visuals**: `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/{compare_final.png,compare_build.gif}` re-rendered from live binaries.
- **`qwen4` Phase 3A Dual-View A/B** — saved in `bench/results/phase3a-qwen4-2026-12-29.md`:
  - **`ilo-dense`**: **5/10 `pass@1`** (`T5=21–49` tokens, `2.5s–7.4s` on 4/5 passing tasks)
  - **`ilo-clear`**: 0/10 `pass@1`
- **Experiment J v3 (unseen seeds `1001`–`1002`, 4 kernel workloads, structured `ilo check --json` + `fix_plan` repair + repeat-code early-stop)** — full log in `research/agent-language-lab/RESULTS.md` (`48/48` independent verification checks passing):
  - **`agy_helium` (`ilo_clear`)**: **4/4 (100%) first-pass verified** (`0` repairs, `297 ms` tool ms vs Python `1,100 ms`).
  - **`spark3` & `spark1_nemochonk`**: `ilo_clear` beat dense `.@` `4–5×` on tokens per verified success (`2/4` vs `1/4`); repeat-code early-stop cut `spark4_ilo` dense `ilo` token spend by `42%`.
- **`iloBench v2` (6 real-world domains × 11 installed languages + prompt ablation + native AOT/`--rs`)** — harness in `bench/ilobench_v2/`, full report in `bench/results/ilobench-v2-report.md`:
  - **11-language matrix (`agy_helium`, 66 jobs, `65/66` verified)**: `ilo` (`10.65 ms`) and `ilo_clear` (`10.87 ms`) are the **#1 fastest check+exec loop** (beating Bash `15.2 ms`, Ruby `18.1 ms`, Node `56.1 ms`, Python `66.5 ms`, Go `137.1 ms`, TypeScript `137.1 ms`, Rust `191.4 ms`, Zig `4,791 ms`). Dense `ilo` (`379` median `o200k_base` tokens) is smaller than TypeScript (`390`), PHP (`392`), Rust (`416`), Go (`560`), and Zig (`826`).
  - **Prompt ablation (`zero` / `minimal` / `full ai.txt`)**: `full ai.txt` (~1,200 tok) beats `minimal` (~200 tok) on both pass rate and total generation cost (`3/3` first-pass, `0` repairs, `3.1×` fewer emitted tokens on `agy_helium`). Zero-prompt dense `.@` is `0/6` across Helium & Hydrogen.
  - **Official `ilo -ai --clear` spec (`clear-spec.md`, v3 pipelines + unified `??`)**:
    - `agy_helium` v3: **6/6 first-pass** (`0.00` repairs), median source `o200k_base` **`379` (-42%, matching dense `.@` and beating TS/PHP/Rust/Go/Zig)**, avg emitted `T5` **`972` (-78%, beating TS/Rust/PHP/Go)**, `csv_etl` `T6` dropped `2,190 → 1,165` (-47%; suite avg `T6=2,016` vs `1,876` v2 / `5,181` initial).
    - `agy_hydrogen` v3: median source `o200k_base` dropped `466.5 → 378.5` (-19%), `csv_etl` `T6` `3,009 → 1,720` (-43%), `5/6` verified (1 `agy` double-JSON wrapper on `finance_invoice`).
  - **Multi-model confirmation (`clear-spec.md` v2, 4 models, 24 jobs)**: **23/24 (95.8%) verified, 21/24 (87.5%) first-pass**: `agy_helium` 6/6, `agy_hydrogen` 6/6, `spark3_qwen4` 6/6 (4/6 first-pass), `spark1_nemochonk` 5/6 first-pass (`o200k=355`, `T6=1,150`).
  - **Native speed across all 6 domains (`n=9` median, exact stdout verified, post PR #864 native Cranelift HOF closure trampolines + native `mget-or` + `--rs` `fmt`/`sort_by`)**:
    - **`ilo build --rs`**: **6/6 v2 AND 6/6 v3 (12/12) domains at `1.77 ms` suite median** (`500–541 KB`) — beats hand-generated **Zig (`2.12 ms`)**, **Rust (`2.22 ms`)**, **Go (`3.07 ms`)**, and **Python (`16.70 ms`, `9.4×` faster)**.
    - **`ilo build` (Cranelift AOT, zero `rustc`)**: **6/6 domains at `1.88 ms` suite median** (`1.66–2.28 ms`, **`652–768 KB` across ALL 6/6 domains including HOF closures `csv_etl` `729 KB` & `voxel_car_mini` `707 KB`** — down from `5.6–5.9 MB`), beating **Zig (`2.12 ms`)**, **Rust (`2.22 ms`)**, **Go (`3.07 ms`)**, and **Python (`16.70 ms`, `8.9×` faster)** with **zero `rustc` toolchain**.
- **3-Axis Agent Execution Benchmark (`bench/agent_exec_bench/`)** — full report in `bench/results/agent-exec-3axis-report.md`:
  - **Axis 1 (Sandboxed End-to-End Latency, `n=15` median)**: `ilo exec --capsule` **`3.82 ms`** (`2.68 KB` capsule, zero-trust HMAC + AST re-derivation + least-privilege sandbox), `ilo verify-capsule` **`3.86 ms`**, Verified Code Mode 3-tool composition + HMAC receipt **`4.10 ms`**, `ilo run --sandbox` **`4.11 ms`** — **3.0–7.6× faster** than real macOS `sandbox-exec`-wrapped Bash (`12.23 ms`), Ruby (`15.38 ms`), Python (`21.55 ms`), and Node (`31.32 ms`), and **3.5× faster than naked Python (`14.29 ms`)**; zero-`rustc` Cranelift AOT compiles in `54.03 ms` (`2.2×` faster than Go, `2.7×` faster than Rust) and executes in `1.87 ms`.
  - **Axis 2 (Amortized Billed Tokens per Verified Task, `agy_helium`)**: `ilo_clear` v3 hits **6/6 first-pass (0.00 repairs)**, `T5 = 972` (beating TS/Rust/PHP/Go/Zig), `3,119` billed tokens/task at `N = 10` (`3,001` at `N = 100`, within `6.6%` of Go and `3.9×` cheaper than Zig).
  - **Axis 3 (Adversarial Containment, 10 Live Payloads)**: **10/10 blocked natively by `ilo` (`3.69–4.50 ms` for runtime/capsule gates, `35.65 ms` for `ilo diff --base HEAD`)** with zero containers (and caught + fixed a real dangling-symlink `--rw-dir` escape in `src/caps.rs`).

## Ecosystem / Playground (Deferred — On Hold Until Requested)

- `/Users/dan/code/future-of-agents/ilo-site/src/pages/playground.astro`: Emery-style live split-pane playground wired to `POST /api/prove` with live `dense` updates and offline fallback.
- `/Users/dan/code/future-of-agents/ilo-site/src/pages/api/prove.ts`: `schemaVersion: 1` endpoint wired to real `ilo fmt --dense` / `ilo prove --json --compact`.
- `docs/agentlanguages-dev-update.md`: local-only draft (`docs/` is in `.gitignore`) — update with `iloBench v2` + `emery-cars` numbers when ready to submit.
- `crmne/emery-cars`: keep local comparison + visuals unpublished until explicitly requested (upstream PR vs blog post decision deferred).

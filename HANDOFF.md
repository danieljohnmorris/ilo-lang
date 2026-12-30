# ilo v2.0.0 Handoff

Updated: 2026-12-30
Active repo: `/Users/dan/code/future-of-agents/ilo-v26.13-work` (`main` @ `36bc7dbb`, clean worktree)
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

## Benchmarks

- **Sculpted Voxel-Car (`emery-cars` local comparison)** — full report in `bench/results/emery-cars-local-comparison.md`:
  - **Tokens (`emery-cars/count.py` rules)**: `ilo/car.@` = **`2,465 o200k_base`** (`2,449 cl100k_base`, 104 code lines) — decisively beats Emery (`2,887` mean / `2,954` `car1`), Ruby (`3,211` / `3,227`), Rattle (`3,734`), Blood (`3,740`), and Rust (`3,873` / `4,028`) with byte-identical `885,248`-byte sculpted supercar geometry (`sha256=e2f41573e993ec7a...`).
  - **Runtime (`n=15` interleaved, same host)**:
    - `ilo build --rs`: **`3.68 ms` min / `3.84 ms` med** (`0.97×` Emery) — **outright beats both Emery (`3.95 ms` med) and hand-written Rust (`4.57 ms` med)**, ~11.0× faster than Ruby (`42.40 ms`).
    - `ilo build` (Cranelift AOT, zero `rustc`): **`11.62 ms` min / `12.15 ms` med** (`3.08×` Emery, ~3.5× faster than Ruby; `1.73×` control-normalized gain over PR #847).
    - `ilo run --jit`: **`37.73 ms` min / `38.16 ms` med** (`0.90×` Ruby, now faster than Ruby `42.58 ms`; `2.02×` control-normalized gain over PR #847).
    - `ilo run` (VM): **`170.03 ms` min / `171.00 ms` med** (`4.02×` Ruby).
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
  - **Official `ilo -ai --clear` spec (`clear-spec.md`, v2)**: across all 6 domains (`agy_helium`), hit **6/6 (100%) first-pass verified** with **`0.00` avg repairs** (`-100%` vs `1.83`), cutting emitted tokens `T5` `-73%` (`4,472 → 1,216`, beating Go `1,465`), reasoning tokens `T6` `-64%` (`5,181 → 1,876`, matching Bash `1,820`), and source `o200k_base` `-31%` (`651 → 448`).
  - **Native speed across all 6 domains (`n=9` median, exact stdout verified)**: **`ilo build --rs`** compiled **6/6 domains** at **`1.87 ms` median** — outright beating hand-generated **Zig (`2.36 ms`)**, **Rust (`2.47 ms`)**, and **Go (`3.13 ms`)**; standalone **Cranelift AOT (`ilo build`, zero `rustc`)** now covers **6/6 domains** at **`3.18 ms` median** (`2.41–3.71 ms`, matching Go `3.13 ms` and `5.6×` faster than Python `17.72 ms`).

## Ecosystem / Playground (Deferred — On Hold Until Requested)

- `/Users/dan/code/future-of-agents/ilo-site/src/pages/playground.astro`: Emery-style live split-pane playground wired to `POST /api/prove` with live `dense` updates and offline fallback.
- `/Users/dan/code/future-of-agents/ilo-site/src/pages/api/prove.ts`: `schemaVersion: 1` endpoint wired to real `ilo fmt --dense` / `ilo prove --json --compact`.
- `docs/agentlanguages-dev-update.md`: local-only draft (`docs/` is in `.gitignore`) — update with `iloBench v2` + `emery-cars` numbers when ready to submit.
- `crmne/emery-cars`: keep local comparison + visuals unpublished until explicitly requested (upstream PR vs blog post decision deferred).

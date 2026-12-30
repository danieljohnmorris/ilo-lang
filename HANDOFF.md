# ilo v2.0.0 Handoff

Updated: 2026-12-30
Active repo: `/Users/dan/code/future-of-agents/ilo-v26.13-work` (`main` @ `aef2bda9`, clean worktree)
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
- **PR #850 (`aef2bda9`)**: `feat(rust-backend): add i64 specialization, prnt-u32-le fusion, and general types/HOFs` (interval-bounded `i128` specialization, zero-alloc row-buffer fusion, records/Option/Result/Match/Maps/text+list+fs builtins/HOF closures, runtime `O_NOFOLLOW` fs capability gating)

## Benchmarks

- **Sculpted Voxel-Car (`emery-cars` local comparison)** — full report in `bench/results/emery-cars-local-comparison.md`:
  - **Tokens (`emery-cars/count.py` rules)**: `ilo/car.@` = **`2,465 o200k_base`** (`2,449 cl100k_base`, 104 code lines) — decisively beats Emery (`2,887` mean / `2,954` `car1`), Ruby (`3,211` / `3,227`), Rattle (`3,734`), Blood (`3,740`), and Rust (`3,873` / `4,028`) with byte-identical `885,248`-byte sculpted supercar geometry (`sha256=e2f41573e993ec7a...`).
  - **Runtime (`n=15` interleaved, same host)**:
    - `ilo build --rs`: **`3.68 ms` min / `3.84 ms` med** — **outright beats both Emery (`3.95 ms` med) and hand-written Rust (`4.57 ms` med)**, ~11.0× faster than Ruby (`42.40 ms`), **31.3× faster** than baseline `120.04 ms`.
    - `ilo build` (Cranelift AOT, zero `rustc`): **`11.62 ms` min / `12.15 ms` med** (down from `120.04 ms` → `29.26 ms` → **`12.15 ms`**, **9.9× faster** overall, ~3.5× faster than Ruby).
    - `ilo run --jit`: **`37.73 ms` min / `38.16 ms` med** (down from `119.87 ms` — **3.1× faster**, now faster than Ruby `42.58 ms`!).
    - `ilo run` (VM): **`170.03 ms` min / `171.00 ms` med** (down from `288.84 ms` — **1.7× faster**).
  - **Visuals**: `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/{compare_final.png,compare_build.gif}` re-rendered from live binaries.
- **`qwen4` Phase 3A Dual-View A/B** — saved in `bench/results/phase3a-qwen4-2026-12-29.md`:
  - **`ilo-dense`**: **5/10 `pass@1`** (`T5=21–49` tokens, `2.5s–7.4s` on 4/5 passing tasks)
  - **`ilo-clear`**: 0/10 `pass@1`

## Ecosystem / Playground

- `/Users/dan/code/future-of-agents/ilo-site/src/pages/playground.astro`: Emery-style live split-pane playground wired to `POST /api/prove` with live `dense` updates and offline fallback.
- `/Users/dan/code/future-of-agents/ilo-site/src/pages/api/prove.ts`: `schemaVersion: 1` endpoint wired to real `ilo fmt --dense` / `ilo prove --json --compact`.
- `docs/agentlanguages-dev-update.md`: local-only draft (`docs/` is in `.gitignore`).

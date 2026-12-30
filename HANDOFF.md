# ilo v2.0.0 Handoff

Updated: 2026-12-29
Active repo: `/Users/dan/code/future-of-agents/ilo-v26.13-work` (`main` @ `8f7e7762`)
Untouched checkout: `/Users/dan/code/future-of-agents/ilo` (`experiment/compact-spec` @ `69565d44`, 54 uncommitted files — left untouched; `bench/JOURNEY.md` and `bench/MANIFESTO-METRIC.md` are already present in `ilo-v26.13-work/bench/`).

## Merged PRs

- **PR #835 (`7073ae21`)**: `feat(phase4): add opt-in ilo prove (SMT-LIB2 + Z3 hybrid + counterexamples + MCP)`
- **PR #836 (`157ff809`)**: `feat(phase3a): bijective ilo-clear <-> ilo-dense dual-view on v2.0.0`
- **PR #837 (`86151a8d`)**: `feat(tier-a): structured diagnostics, FixSafety, auto-compact JSON, vacuity/ledger, semantic diff, graph hashes & ilo_speculative_check`
- **PR #838 (`f1609ea0`)**: `feat(tier-b): ilo facts --json static witness export and unified compact JSON envelopes`
- **PR #839 (`3f2fbcb9`)**: `feat(phase1): wire --compact/--no-compact into ilo fix --json`
- **PR #840 (`5a0bee22`)**: `feat(phase1): emit schemaVersion: 1 envelope on stdout for ilo check --json`
- **PR #841 (`ecb835e6`)**: `feat(phase2): add RAII-scoped EffectMocks module for deterministic shadow test mocking`
- **PR #842 (`3287e756`)**: `feat(phase1): wire effect_mock hooks into /fs, /http, /time, and /rand builtins`
- **PR #843 (`8f7e7762`)**: `fix(test): serialize GITHUB_TOKEN env var tests in pkg.rs to fix CI race` (also updated `tests/v26_10_cross_engine_receipts.rs` and `src/mcp_sandbox.rs` for the `ilo check --json` `schemaVersion: 1` `stdout` envelope).

## Benchmarks

- Saved `qwen4` Phase 3A dual-view A/B results in `bench/results/phase3a-qwen4-2026-12-29.md`:
  - **`ilo-dense`**: **5/10 `pass@1`** (`T5=21–49` tokens, `2.5s–7.4s` on 4/5 passing tasks)
  - **`ilo-clear`**: 0/10 `pass@1`
  - `python`: 0/10 (`--allow-unsafe-python` disabled)
  - `dsv41` / `inkling2`: unreachable/timed out

## Ecosystem / Playground

- `/Users/dan/code/future-of-agents/ilo-site/src/pages/playground.astro`: Emery-style live split-pane playground wired to `POST /api/prove` with live `dense` updates and offline fallback.
- `/Users/dan/code/future-of-agents/ilo-site/src/pages/api/prove.ts`: `schemaVersion: 1` stub ready to swap for real `ilo fmt --dense` / `ilo prove --json` (or lazy-loaded WASM) on deploy.
- `docs/agentlanguages-dev-update.md`: local-only draft (`docs/` is in `.gitignore`).

# Local `emery-cars` Sculpted Voxel-Car Benchmark (`ilo` v2.0.0)

Date: 2026-12-30  
Commit: `2794ee95` (`main`, PRs #844–#847 merged)  
Host: Apple Silicon macOS (`rustc 1.100.0`, `--edition 2024 -C opt-level=3 -C codegen-units=1`)  
Source: `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/car.@` *(local only — NOT committed or pushed to `crmne/emery-cars`)*

## Verification

- `ilo check --strict car.@`: **0 errors, 0 warnings**
- Output size: **`885,248` bytes** (`112 × 38 × 52` little-endian `u32` RGB voxels)
- Byte-identical SHA-256 across all 4 `ilo` engines (`--rs`, Cranelift AOT, Cranelift JIT, VM):
  `e2f41573e993ec7a22fc515290c0b719d9fa1905a7bb068dcb353d6113aa0a9e` (exact match with the pre-rewrite sculpted supercar geometry — zero visual downgrade).

## Token & Line Count Comparison

Measured using `emery-cars/count.py` rules (non-blank, non-comment lines; `tiktoken 0.14.0`):

| Language | Code Lines (Raw) | `o200k_base` | `cl100k_base` | Delta vs `ilo` (`o200k`) |
|---|---:|---:|---:|---:|
| **`ilo` (`car.@`, Phase 1+2)** | **104** *(130)* | **2,465** | **2,449** | **baseline** |
| Emery (`car1.ey` local / README 6-car mean) | 213 *(236)* | 2,954 *(2,887 mean)* | 2,928 | +489 (+19.8%) / +422 (+17.1%) |
| `ilo` (before Phase 1) | 218 *(269)* | 3,094 | — | +629 (+25.5%) |
| Ruby (`car1.rb` local / README 6-car mean) | 244 *(279)* | 3,227 *(3,211 mean)* | 3,214 | +762 (+30.9%) |
| Rattle *(README 6-car mean)* | — | *(3,734 mean)* | — | +1,269 (+51.5%) |
| Blood *(README 6-car mean)* | — | *(3,740 mean)* | — | +1,275 (+51.7%) |
| Rust (`car1.rs` local / README 6-car mean) | 392 *(414)* | 4,028 *(3,873 mean)* | 4,035 | +1,563 (+63.4%) |

### Key Token-Density Findings

- **Phase 1 language upgrades** (`val` top-level scalar constants, `//` floor division, `within` builtin, `0x` hex literals) + parenthesis-free Polish notation cut `car.@` from **3,094 → 2,465 `o200k_base` tokens (-20.3%)** and **218 → 104 code lines (-52.3%)** while preserving byte-for-byte identical output.
- **BPE tokenizer note on `0x` hex literals**: `o200k_base` merges 3-digit decimal runs (`6067612` = 4 tokens) while splitting mixed-alphanumeric hex (`0x5c959c` = 7 tokens). Keeping all RGB colors in readable `0xRRGGBB` hex (matching Emery/Rust/Ruby) still beat Emery's `2,887` mean by **422 tokens (-14.6%)** and `car1.ey`'s `2,954` by **489 tokens (-16.6%)**.

## Runtime Comparison (`n=15` Interleaved Runs, Same Host)

### Measurement Method & Baseline Definition

- **Harness**: Python `time.perf_counter()` around `subprocess.run(cmd, stdout=subprocess.PIPE, check=True)` capturing all `885,248` bytes of stdout per run, with 1 warmup invocation followed by `n=15` interleaved rounds across all targets so host frequency/thermal state is shared equally.
- **What is timed**: Full process wall-clock time including OS process startup and stdout capture. Ahead-of-time binaries (`emery1`, `rust1`, `ilo1_rs`, `ilo1_aot`) are compiled once before timing; interpreted/JIT commands (`ruby --disable-gems ruby/car1.rb`, `ilo run --jit car.@`, `ilo run car.@`) include runtime/JIT startup per invocation.
- **Commands timed**:
  - `Emery (car1)`: `build/emery1` (compiled via `rustc --edition 2024 -C opt-level=3 -C codegen-units=1`)
  - `Rust (car1)`: `build/rust1` (compiled via `rustc --edition 2024 -C opt-level=3 -C codegen-units=1`)
  - `ilo build --rs`: `build/ilo1_rs` (compiled via `ilo build car.@ --rs -o build/ilo1_rs`)
  - `ilo build (AOT)`: `build/ilo1_aot` (compiled via `ilo build car.@ -o build/ilo1_aot`)
  - `Ruby (car1)`: `ruby --disable-gems ruby/car1.rb`
  - `ilo run --jit`: `target/release/ilo run --jit car.@`
  - `ilo run (VM)`: `target/release/ilo run car.@`
- **Prior baseline (`120.04 ms` median)**: `ilo build` Cranelift AOT binary on commit `9afbfc0e` (PR #845, using `OP_CALL_BUILTIN_TREE` tree-bridge for `prnt-u32-le`, prior to native buffered `OP_PRNT_U32_LE` and `ilo build --rs` in PR #847 / `2794ee95`). Speedup ratios below divide `120.04 ms` by the new warm-boost median.

### Compiled Binaries & Ruby (warm-boost interleaved, `n=15`)

| Target | Min | Median | Mean | Speedup vs Before (`120.04 ms`) |
|---|---:|---:|---:|---:|
| Emery (`car1`, `rustc -O3`) | 4.88 ms | **5.48 ms** | 5.92 ms | — |
| Rust (`car1`, `rustc -O3`) | 5.54 ms | **6.21 ms** | 6.88 ms | — |
| **`ilo build --rs`** (`rustc -O3`) | **5.94 ms** *(4.69 ms idle)* | **6.71 ms** *(5.03 ms idle)* | 7.25 ms | **17.9× faster** |
| **`ilo build`** (Cranelift AOT) | **26.25 ms** | **29.26 ms** | 30.71 ms | **4.1× faster** |
| Ruby (`car1`, `ruby --disable-gems`) | 50.39 ms | **54.96 ms** | 60.49 ms | — |

### Full 7-Engine Interleaved Run (including JIT & VM, `n=15`)

| Target | Output Bytes | SHA-256 (prefix) | Min | Median | Mean |
|---|---:|---|---:|---:|---:|
| Emery (`car1`) | 885,248 | `43270b7c64f47ceb` | 4.93 ms | 6.39 ms | 7.33 ms |
| Rust (`car1`) | 885,248 | `0039f518409babfb` | 5.59 ms | 7.07 ms | 7.54 ms |
| **`ilo build --rs`** | 885,248 | `e2f41573e993ec7a` | 6.45 ms | 7.52 ms | 10.62 ms |
| **`ilo build` (Cranelift AOT)** | 885,248 | `e2f41573e993ec7a` | 27.21 ms | 31.22 ms | 38.20 ms |
| Ruby (`car1`) | 885,248 | `9366c471f8179301` | 52.90 ms | 66.31 ms | 69.94 ms |
| **`ilo run --jit`** | 885,248 | `e2f41573e993ec7a` | 88.43 ms | 119.87 ms | 121.94 ms |
| **`ilo run` (VM)** | 885,248 | `e2f41573e993ec7a` | 212.17 ms | 288.84 ms | 287.89 ms |

## Visuals

Re-rendered from actual 885,248-byte stdout streams using `draw.rb`'s 8×10 isometric projection:
- `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/compare_final.png`
- `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/compare_build.gif`

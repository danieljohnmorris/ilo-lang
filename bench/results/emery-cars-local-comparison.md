# Local `emery-cars` Sculpted Voxel-Car Benchmark (`ilo` v2.0.0)

Date: 2026-12-30  
Commit: `aef2bda9` (`main`, PRs #844–#850 merged)  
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

### Compiled Binaries & Ruby (interleaved, `n=15`)

| Target | Min | Median | Mean | Speedup vs Before (`120.04 ms`) |
|---|---:|---:|---:|---:|
| **`ilo build --rs`** (`rustc -O3`, `i64` spec + row-buffer fusion) | **3.68 ms** | **3.84 ms** | **3.89 ms** | **31.3× faster** |
| Emery (`car1`, `rustc -O3`) | 3.81 ms | **3.95 ms** | 4.01 ms | — |
| Rust (`car1`, `rustc -O3`) | 4.27 ms | **4.57 ms** | 4.53 ms | — |
| **`ilo build`** (Cranelift AOT, native IR + inlining) | **11.62 ms** | **12.15 ms** | **12.19 ms** | **9.9× faster** |
| Ruby (`car1`, `ruby --disable-gems`) | 41.89 ms | **42.40 ms** | 42.46 ms | — |

### Full 7-Engine Interleaved Run (including JIT & VM, `n=15`)

| Target | Output Bytes | SHA-256 (prefix) | Min | Median | Mean |
|---|---:|---|---:|---:|---:|
| **`ilo build --rs`** | 885,248 | `e2f41573e993ec7a` | **3.87 ms** | **4.07 ms** | **4.07 ms** |
| Emery (`car1`) | 885,248 | `43270b7c64f47ceb` | 4.03 ms | 4.20 ms | 4.26 ms |
| Rust (`car1`) | 885,248 | `0039f518409babfb` | 4.41 ms | 4.75 ms | 4.69 ms |
| **`ilo build` (Cranelift AOT)** | 885,248 | `e2f41573e993ec7a` | **12.19 ms** | **12.43 ms** | **12.50 ms** |
| **`ilo run --jit`** | 885,248 | `e2f41573e993ec7a` | **37.73 ms** | **38.16 ms** | **38.25 ms** |
| Ruby (`car1`) | 885,248 | `9366c471f8179301` | 42.22 ms | 42.58 ms | 42.58 ms |
| **`ilo run` (VM)** | 885,248 | `e2f41573e993ec7a` | **170.03 ms** | **171.00 ms** | **171.17 ms** |

### Speedup Progression Across PRs

| Engine | Baseline (`9afbfc0e`, PR #845) | After PR #847 (`2794ee95`) | After PR #849 + #850 (`aef2bda9`) | Total Speedup |
|---|---:|---:|---:|---:|
| `ilo build --rs` | — | 6.71 ms med | **3.84 ms med** | **1.75× over PR #847** (beats Emery `3.95 ms` & Rust `4.57 ms`) |
| `ilo build` (Cranelift AOT) | 120.04 ms med | 29.26 ms med | **12.15 ms med** *(~6.8 ms macOS dyld + ~5.4 ms compute)* | **9.9× faster** |
| `ilo run --jit` | — | 119.87 ms med | **38.16 ms med** | **3.1× faster** (faster than Ruby `42.58 ms`) |
| `ilo run` (VM) | — | 288.84 ms med | **171.00 ms med** | **1.7× faster** |

## Visuals

Re-rendered from actual 885,248-byte stdout streams using `draw.rb`'s 8×10 isometric projection:
- `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/compare_final.png`
- `/Users/dan/code/future-of-agents/comparators/emery-cars/ilo/compare_build.gif`

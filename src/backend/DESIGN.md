# Codegen Layer Design

Architecture reference for ilo's pluggable codegen layer (`src/backend/`).

## Goal

Decouple ilo's frontend (lex + parse + verify) from code generation so multiple backends consume the same verified AST (`crate::ast::Program`) without duplicating frontend logic.

## Active Backends

| Backend | CLI Flag | Output | Strategy |
| --- | --- | --- | --- |
| `cranelift` | `ilo build <file>` (default) | native binary | Cranelift AOT, zero external compiler toolchain |
| `python` | `ilo build <file> --py` | `.py` source | Direct AST-to-Python emission |
| `rust` | `ilo build <file> --rs` | native binary (or `--emit-rs`) | Typed AST-to-Rust emission + `rustc -O3` |

*(Historical note: the experimental Zero v1 `--0`/`--0bin`, WASM Component, LLVM JIT, JS, and HIR subsystems from 0.13.x were removed in commit `5b6a850a`.)*

## Architecture

```
ilo source
   ↓
[Lexer]
   ↓
[Parser]
   ↓
[Verified AST (Program)]
   ↓
[Backend trait (`src/backend/mod.rs`)]
   ↓           ↓           ↓
Cranelift    Python       Rust
```

## Backend Trait

```rust
pub trait Backend {
    /// Canonical identifier for the backend.
    const NAME: &'static str;

    /// Per-backend configuration.
    type Config;

    /// Produce the output artefact from the verified AST.
    fn emit(
        &self,
        program: &crate::ast::Program,
        config: Self::Config,
    ) -> Result<Artefact, BackendError>;
}
```

All `BackendError` variants (`Io`, `CodegenFailed`, `UnsupportedFeature`) serialise via `BackendError::to_json()` for structured `ilo build --json` output.

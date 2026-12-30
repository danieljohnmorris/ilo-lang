//! Rust transpiler & native compilation backend (`ilo build <file.@> --rs`).
//!
//! Lowers typed `ilo` AST into clean, idiomatic Rust using native `i64`/`f64`/
//! `bool`/`Vec`/`BTreeMap`/`Option`/`Result`, `#[inline(always)]` helpers, and
//! a 64 KiB buffered `stdout.lock()` writer. Fails closed with
//! [`BackendError::UnsupportedFeature`] on dynamic or unimplemented constructs
//! rather than emitting broken Rust.
//!
//! ## Capability note
//! Compiled `--rs` binaries are standalone native executables (matching `ilo build`
//! Cranelift AOT). Generated `/fs` builtins (`rd`, `wr`) enforce runtime
//! `ILO_SANDBOX`, `ILO_ALLOW_READ`, and `ILO_ALLOW_WRITE` policies when set.
//!
//! ## CLI surface
//!
//! ```text
//! ilo build file.@ --rs                     # compile native binary via rustc
//! ilo build file.@ --rs -o out              # compile native binary to `out`
//! ilo build file.@ --rs --emit-rs out.rs    # emit Rust source and compile binary
//! ilo build file.@ --emit-rs out.rs         # emit Rust source only
//! ```

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

use super::{Artefact, ArtefactKind, ArtefactMetadata, Backend, BackendError};
use crate::ast::Program;

pub mod emit;
pub(crate) mod int_spec;

pub use emit::emit_program as emit_to_string;

/// The Rust transpiler / `rustc` native backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct RustBackend;

/// Configuration for [`RustBackend`].
pub struct RustConfig<'a> {
    /// Entry function name to invoke from `fn main()`.
    pub entry: &'a str,
    /// Output path (native binary when `compile_binary` is true, or `.rs` source
    /// when `compile_binary` is false).
    pub output_path: PathBuf,
    /// Optional path where generated Rust source should also be saved.
    pub emit_rs_path: Option<PathBuf>,
    /// When true, invoke `rustc --edition 2024 -C opt-level=3 -C codegen-units=1`
    /// to compile the emitted Rust into a native executable at `output_path`.
    pub compile_binary: bool,
}

impl Backend for RustBackend {
    const NAME: &'static str = "rust";

    type Config = RustConfig<'static>;

    fn emit(&self, program: &Program, config: Self::Config) -> Result<Artefact, BackendError> {
        emit(program, config)
    }
}

/// Emit Rust source and optionally compile it to a native binary with `rustc`.
pub fn emit(program: &Program, config: RustConfig<'_>) -> Result<Artefact, BackendError> {
    let mut source = emit::emit_program(program, config.entry)?;
    if !source.ends_with('\n') {
        source.push('\n');
    }

    if !config.compile_binary {
        let target = config.emit_rs_path.unwrap_or(config.output_path);
        std::fs::write(&target, &source)?;
        return Ok(Artefact {
            path: target,
            kind: ArtefactKind::SourceFile {
                ext: "rs".to_string(),
            },
            metadata: ArtefactMetadata {
                entry: Some(config.entry.to_string()),
                notes: vec!["rust-source".to_string()],
            },
        });
    }

    // Write generated Rust source either to the requested `--emit-rs` path
    // or to a secure, auto-cleaned temporary `.rs` file.
    let _temp_guard: Option<tempfile::NamedTempFile>;
    let rs_path: PathBuf = if let Some(ref save_path) = config.emit_rs_path {
        std::fs::write(save_path, &source)?;
        _temp_guard = None;
        save_path.clone()
    } else {
        let mut tmp = tempfile::Builder::new()
            .prefix("ilo_rs_")
            .suffix(".rs")
            .tempfile()?;
        tmp.write_all(source.as_bytes())?;
        tmp.flush()?;
        let p = tmp.path().to_path_buf();
        _temp_guard = Some(tmp);
        p
    };

    let output = Command::new("rustc")
        .args([
            "--edition",
            "2024",
            "-C",
            "opt-level=3",
            "-C",
            "codegen-units=1",
            "-A",
            "warnings",
            "-o",
        ])
        .arg(&config.output_path)
        .arg(&rs_path)
        .output()
        .map_err(|e| BackendError::CodegenFailed {
            code: "ILO-B020",
            message: format!("failed to invoke rustc: {e}"),
            span: None,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(BackendError::CodegenFailed {
            code: "ILO-B021",
            message: format!("rustc failed ({}): {}", output.status, stderr.trim()),
            span: None,
        });
    }

    let mut notes = vec!["rustc-opt3".to_string()];
    if let Some(p) = config.emit_rs_path {
        notes.push(format!("emit-rs:{}", p.display()));
    }

    Ok(Artefact {
        path: config.output_path,
        kind: ArtefactKind::NativeBinary,
        metadata: ArtefactMetadata {
            entry: Some(config.entry.to_string()),
            notes,
        },
    })
}

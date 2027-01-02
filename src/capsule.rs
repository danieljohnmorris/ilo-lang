//! First-class verifiable wire capsules (`ilo pack` / `ilo verify-capsule` / `ilo exec --capsule`).
//!
//! A wire capsule (`schemaVersion: 1`, `.ilocap.json`) packages an `ilo` program
//! into a compact, canonical, self-verifying envelope designed for agent-to-agent
//! transport and zero-trust `<5 ms` verification prior to sandboxed execution:
//!
//! - `source_dense`: canonical dense `.@` payload (both `.iloc` and `.@` inputs are
//!   canonicalized into `.@` on pack; `use` imports are rejected fail-closed so
//!   capsules are strictly self-contained).
//! - `semantic_hashes`: per-function `def_sig_hash` & `fn_hash` (BLAKE3) plus a
//!   whole-program SHA-256 digest.
//! - `capabilities`: ground-truth statically inferred required effects
//!   (`io:stdin`, `io:stdout`, `fs`, `http`, `env`, `run`, `spawn`, `time`, `rand`,
//!   `tool:<name>`) + recommended resource limits (`max_steps`, `max_output_bytes`).
//! - `facts`: static effect/obligation witnesses from `crate::facts`.
//! - `proof`: optional `ilo prove` Z3/interval verdict algebra + `assumption_ledger`.
//! - `signature`: optional HMAC-SHA256 over the canonical key-sorted JSON payload,
//!   verified in constant time via `subtle::ConstantTimeEq`.
//!
//! Zero-trust invariant: `verify_capsule` NEVER trusts metadata claims blindly. It
//! verifies the signature (when signed or when a key is supplied), checks SHA-256
//! integrity, re-parses `source_dense`, re-verifies types/effects, re-derives every
//! required capability directly from the AST (rejecting capability-lying capsules),
//! re-checks semantic hashes and facts, and enforces caller policy before any code
//! is allowed to run.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::ast::{self, Decl, Expr, Program, Spanned, Stmt};
use crate::builtins::Builtin;
use crate::caps::{Caps, Policy};
use crate::codegen::fmt;
use crate::facts::{self, FunctionFact};
use crate::graph::{compute_def_sig_hash, compute_fn_hash};
use crate::lexer;
use crate::parser;
use crate::receipt::{canonical_json_bytes, sha256_hex};
use crate::smt::{self, ProofObligation, SolverMode};
use crate::verify;

type HmacSha256 = Hmac<Sha256>;

pub const CAPSULE_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CAPSULE_MAX_STEPS: u64 = 1_000_000;
pub const DEFAULT_CAPSULE_MAX_OUTPUT_BYTES: u64 = 1_048_576;
const MIN_SIGNING_KEY_BYTES: usize = 16;

/// Structured error returned by capsule pack / verify / exec operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleError {
    pub code: &'static str,
    pub message: String,
}

impl CapsuleError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CapsuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for CapsuleError {}

/// Per-function semantic hashes (BLAKE3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FunctionHashes {
    pub def_sig_hash: String,
    pub fn_hash: String,
}

/// Whole-program and per-function semantic hashes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapsuleSemanticHashes {
    pub program_sha256: String,
    pub functions: BTreeMap<String, FunctionHashes>,
}

/// Recommended sandbox resource ceilings for executing a capsule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapsuleLimits {
    pub max_steps: u64,
    pub max_output_bytes: u64,
}

/// Statically derived required capabilities and resource ceilings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapsuleCapabilities {
    pub pure: bool,
    pub required_effects: Vec<String>,
    pub recommended_limits: CapsuleLimits,
}

/// Static witness facts embedded in the capsule.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleFacts {
    pub ok: bool,
    pub functions: Vec<FunctionFact>,
}

/// Optional proof report embedded when packing with `--prove`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleProof {
    pub ok: bool,
    pub solver: String,
    pub verdict: String,
    pub proved: usize,
    pub proved_interval: usize,
    pub proved_smt: usize,
    pub counterexamples: usize,
    pub vacuous: usize,
    pub unproved: usize,
    pub evidence_facts: Vec<String>,
    pub assumption_ledger: Vec<String>,
    pub obligations: Vec<ProofObligation>,
}

/// Detached-key HMAC signature block inside the wire capsule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapsuleSignature {
    pub algorithm: String,
    pub key_id: String,
    pub digest: String,
}

/// Canonical versioned wire capsule (`schemaVersion: 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCapsule {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub ilo_version: String,
    pub source_dense: String,
    pub source_sha256: String,
    pub semantic_hashes: CapsuleSemanticHashes,
    pub capabilities: CapsuleCapabilities,
    pub facts: CapsuleFacts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<CapsuleProof>,
    pub created_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<CapsuleSignature>,
}

/// Resolved HMAC signing/verification key material (never serialized or logged).
#[derive(Clone)]
pub struct CapsuleSigningKey {
    pub key_id: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for CapsuleSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapsuleSigningKey")
            .field("key_id", &self.key_id)
            .field("bytes", &"<redacted>")
            .finish()
    }
}

/// Options for `pack_capsule`.
#[derive(Debug, Clone)]
pub struct PackOptions {
    pub prove: bool,
    pub solver: SolverMode,
    pub prove_timeout_ms: u64,
    pub max_steps: u64,
    pub max_output_bytes: u64,
    pub signing_key: Option<CapsuleSigningKey>,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            prove: false,
            solver: SolverMode::Auto,
            prove_timeout_ms: 2_000,
            max_steps: DEFAULT_CAPSULE_MAX_STEPS,
            max_output_bytes: DEFAULT_CAPSULE_MAX_OUTPUT_BYTES,
            signing_key: None,
        }
    }
}

/// Policy and cryptographic requirements for `verify_capsule`.
#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    pub signing_key: Option<CapsuleSigningKey>,
    pub require_pure: bool,
    pub allow_effects: Option<Vec<String>>,
}

/// Machine-readable verification summary returned by `ilo verify-capsule --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapsuleVerifyReport {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub ok: bool,
    pub signed: bool,
    pub signature_verified: bool,
    pub source_sha256: String,
    pub program_sha256: String,
    pub pure: bool,
    pub required_effects: Vec<String>,
    pub proof_verdict: Option<String>,
    pub recommended_limits: CapsuleLimits,
}

/// Output of a successful `verify_capsule`, carrying the freshly re-parsed AST
/// ready for sandboxed execution.
pub struct VerifiedCapsule {
    pub capsule: WireCapsule,
    pub program: Program,
    pub report: CapsuleVerifyReport,
}

/// Load a signing/verification key from either `--sign-key-env <ENV>` or `--key <PATH>`.
pub fn load_signing_key(
    sign_key_env: Option<&str>,
    key_path: Option<&Path>,
) -> Result<Option<CapsuleSigningKey>, CapsuleError> {
    if sign_key_env.is_some() && key_path.is_some() {
        return Err(CapsuleError::new(
            "ILO-CAP-002",
            "cannot pass both --sign-key-env and --key",
        ));
    }
    if let Some(env_name) = sign_key_env {
        let env_name = env_name.trim();
        if env_name.is_empty() {
            return Err(CapsuleError::new(
                "ILO-CAP-002",
                "--sign-key-env requires a non-empty environment variable name",
            ));
        }
        let raw = std::env::var(env_name).map_err(|_| {
            CapsuleError::new(
                "ILO-CAP-002",
                format!("signing key environment variable '{env_name}' is not set"),
            )
        })?;
        let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.len() < MIN_SIGNING_KEY_BYTES {
            return Err(CapsuleError::new(
                "ILO-CAP-002",
                format!(
                    "signing key in '{env_name}' is too short (need at least {MIN_SIGNING_KEY_BYTES} bytes)"
                ),
            ));
        }
        return Ok(Some(CapsuleSigningKey {
            key_id: format!("env:{env_name}"),
            bytes: trimmed.as_bytes().to_vec(),
        }));
    }
    if let Some(path) = key_path {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            CapsuleError::new(
                "ILO-CAP-002",
                format!("failed to read signing key '{}': {e}", path.display()),
            )
        })?;
        let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.len() < MIN_SIGNING_KEY_BYTES {
            return Err(CapsuleError::new(
                "ILO-CAP-002",
                format!(
                    "signing key file '{}' is too short (need at least {MIN_SIGNING_KEY_BYTES} bytes)",
                    path.display()
                ),
            ));
        }
        let id_hash = sha256_hex(path.to_string_lossy().as_bytes());
        return Ok(Some(CapsuleSigningKey {
            key_id: format!("file:{}", &id_hash[..12]),
            bytes: trimmed.as_bytes().to_vec(),
        }));
    }
    Ok(None)
}

/// Parse source from `.iloc` or dense `.@`/`.ilo` into an AST without allowing `use` imports.
pub fn parse_source_self_contained(path: &Path, source: &str) -> Result<Program, CapsuleError> {
    let mut program = if path.extension().and_then(|e| e.to_str()) == Some("iloc") {
        crate::clear::parse_clear(source)
            .map_err(|e| CapsuleError::new("ILO-CAP-003", format!("ilo-clear parse failed: {e}")))?
    } else {
        parse_dense_source(source)?
    };
    ast::resolve_aliases(&mut program);
    ast::desugar_dot_var_index(&mut program);
    reject_imports(&program)?;
    program.source = Some(source.to_string());
    Ok(program)
}

fn parse_dense_source(source: &str) -> Result<Program, CapsuleError> {
    let tokens = lexer::lex(source)
        .map_err(|e| CapsuleError::new("ILO-CAP-003", format!("lex failed: {e}")))?;
    let token_spans: Vec<(lexer::Token, ast::Span)> = tokens
        .into_iter()
        .map(|(t, r)| {
            (
                t,
                ast::Span {
                    start: r.start,
                    end: r.end,
                },
            )
        })
        .collect();
    let (mut program, parse_errors) = parser::parse(token_spans);
    if !parse_errors.is_empty() {
        let msgs: Vec<String> = parse_errors.iter().map(|e| e.to_string()).collect();
        return Err(CapsuleError::new(
            "ILO-CAP-003",
            format!("parse failed: {}", msgs.join("; ")),
        ));
    }
    ast::resolve_aliases(&mut program);
    ast::desugar_dot_var_index(&mut program);
    reject_imports(&program)?;
    program.source = Some(source.to_string());
    Ok(program)
}

fn reject_imports(program: &Program) -> Result<(), CapsuleError> {
    for decl in &program.declarations {
        if let Decl::Use { path, .. } = decl {
            return Err(CapsuleError::new(
                "ILO-CAP-010",
                format!(
                    "wire capsules must be self-contained; 'use {path}' imports are not permitted"
                ),
            ));
        }
    }
    Ok(())
}

/// Map a builtin to its fine-grained capsule capability tag, if side-effectful.
fn builtin_capsule_capability(b: Builtin) -> Option<&'static str> {
    match b {
        // Stdin I/O
        Builtin::Rdin | Builtin::Rdinl | Builtin::ForLine => Some("io:stdin"),
        // Stdout I/O
        Builtin::Prnt | Builtin::PrntU32Le => Some("io:stdout"),
        // Environment variable inspection
        Builtin::Env | Builtin::EnvOr | Builtin::EnvAll => Some("env"),
        // Filesystem access
        Builtin::Rd
        | Builtin::RdJson
        | Builtin::Rdl
        | Builtin::Rdjl
        | Builtin::Rdb
        | Builtin::Wr
        | Builtin::Wra
        | Builtin::Wro
        | Builtin::Wrl
        | Builtin::Ls
        | Builtin::Walk
        | Builtin::Glob
        | Builtin::Fsize
        | Builtin::Mtime
        | Builtin::Isfile
        | Builtin::Isdir => Some("fs"),
        // HTTP / outbound network
        Builtin::Get
        | Builtin::Post
        | Builtin::GetMany
        | Builtin::GetTo
        | Builtin::PstTo
        | Builtin::Getx
        | Builtin::Pstx
        | Builtin::Put
        | Builtin::Pat
        | Builtin::Del
        | Builtin::Hed
        | Builtin::Opt
        | Builtin::GetStream
        | Builtin::GetStreamH
        | Builtin::PostStream
        | Builtin::PostStreamH => Some("http"),
        // External process execution
        Builtin::Run
        | Builtin::Run2
        | Builtin::RunBg
        | Builtin::RunFullEnv
        | Builtin::Run2FullEnv => Some("run"),
        // Detached background thread spawn
        Builtin::Spawn => Some("spawn"),
        // Wall-clock / sleep
        Builtin::Now | Builtin::NowMs | Builtin::Sleep => Some("time"),
        // Non-deterministic randomness
        Builtin::Rnd | Builtin::Rndn | Builtin::RandBytes | Builtin::Seed => Some("rand"),
        _ => None,
    }
}

/// Statically infer the ground-truth sorted list of required capability tags
/// directly from every AST declaration, call, closure, and function reference.
///
/// Never trusts declared effect sigils alone: a function omitting `/fs` still
/// produces `"fs"` if its body (or any referenced helper/closure) calls a
/// filesystem builtin.
pub fn infer_required_effects(program: &Program) -> Vec<String> {
    let mut tool_names: HashSet<String> = HashSet::new();
    let mut fn_names: HashSet<String> = HashSet::new();
    for decl in &program.declarations {
        match decl {
            Decl::Tool { name, .. } => {
                tool_names.insert(name.clone());
            }
            Decl::Function { name, .. } => {
                fn_names.insert(name.clone());
            }
            _ => {}
        }
    }

    let mut effects: BTreeSet<String> = BTreeSet::new();
    // Any declared tool in a capsule counts as a required tool capability.
    for tool in &tool_names {
        effects.insert(format!("tool:{tool}"));
    }

    fn record_name(
        name: &str,
        tool_names: &HashSet<String>,
        fn_names: &HashSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        if let Some(b) = Builtin::from_name(name) {
            if let Some(cap) = builtin_capsule_capability(b) {
                out.insert(cap.to_string());
            }
        } else if tool_names.contains(name) {
            out.insert(format!("tool:{name}"));
        } else if !fn_names.contains(name) {
            // Check canonicalized builtin aliases if any
            if let Some(b) = Builtin::from_name(&name.replace('_', "-")) {
                if let Some(cap) = builtin_capsule_capability(b) {
                    out.insert(cap.to_string());
                }
            }
        }
    }

    fn walk_expr(
        expr: &Expr,
        tool_names: &HashSet<String>,
        fn_names: &HashSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        match expr {
            Expr::Call { function, args, .. } => {
                record_name(function, tool_names, fn_names, out);
                for a in args {
                    walk_expr(a, tool_names, fn_names, out);
                }
            }
            Expr::Ref(name) => {
                // Catch indirect function references (e.g. `map rd paths`, `f = get; f url`).
                record_name(name, tool_names, fn_names, out);
            }
            Expr::BinOp { left, right, .. } => {
                walk_expr(left, tool_names, fn_names, out);
                walk_expr(right, tool_names, fn_names, out);
            }
            Expr::UnaryOp { operand, .. } => walk_expr(operand, tool_names, fn_names, out),
            Expr::Field { object, .. } | Expr::Index { object, .. } => {
                walk_expr(object, tool_names, fn_names, out);
            }
            Expr::Ok(e) | Expr::Err(e) | Expr::Todo(e) | Expr::Panic(e) => {
                walk_expr(e, tool_names, fn_names, out);
            }
            Expr::List(items) => {
                for i in items {
                    walk_expr(i, tool_names, fn_names, out);
                }
            }
            Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
                for (_, v) in fields {
                    walk_expr(v, tool_names, fn_names, out);
                }
            }
            Expr::With { object, updates } => {
                walk_expr(object, tool_names, fn_names, out);
                for (_, v) in updates {
                    walk_expr(v, tool_names, fn_names, out);
                }
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                walk_expr(condition, tool_names, fn_names, out);
                walk_expr(then_expr, tool_names, fn_names, out);
                walk_expr(else_expr, tool_names, fn_names, out);
            }
            Expr::Match { subject, arms } => {
                if let Some(s) = subject {
                    walk_expr(s, tool_names, fn_names, out);
                }
                for arm in arms {
                    walk_stmts(&arm.body, tool_names, fn_names, out);
                }
            }
            Expr::NilCoalesce { value, default } => {
                walk_expr(value, tool_names, fn_names, out);
                walk_expr(default, tool_names, fn_names, out);
            }
            Expr::MakeClosure { fn_name, captures } => {
                record_name(fn_name, tool_names, fn_names, out);
                for c in captures {
                    walk_expr(c, tool_names, fn_names, out);
                }
            }
            Expr::Literal(_) => {}
        }
    }

    fn walk_stmts(
        stmts: &[Spanned<Stmt>],
        tool_names: &HashSet<String>,
        fn_names: &HashSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        for sp in stmts {
            match &sp.node {
                Stmt::Let { value, .. }
                | Stmt::Expr(value)
                | Stmt::Return(value)
                | Stmt::Destructure { value, .. } => {
                    walk_expr(value, tool_names, fn_names, out);
                }
                Stmt::Guard {
                    condition,
                    body,
                    else_body,
                    ..
                } => {
                    walk_expr(condition, tool_names, fn_names, out);
                    walk_stmts(body, tool_names, fn_names, out);
                    if let Some(eb) = else_body {
                        walk_stmts(eb, tool_names, fn_names, out);
                    }
                }
                Stmt::Match { subject, arms } => {
                    if let Some(s) = subject {
                        walk_expr(s, tool_names, fn_names, out);
                    }
                    for arm in arms {
                        walk_stmts(&arm.body, tool_names, fn_names, out);
                    }
                }
                Stmt::ForEach {
                    collection, body, ..
                } => {
                    walk_expr(collection, tool_names, fn_names, out);
                    walk_stmts(body, tool_names, fn_names, out);
                }
                Stmt::While { condition, body } => {
                    walk_expr(condition, tool_names, fn_names, out);
                    walk_stmts(body, tool_names, fn_names, out);
                }
                Stmt::ForRange {
                    start,
                    end,
                    step,
                    body,
                    ..
                } => {
                    walk_expr(start, tool_names, fn_names, out);
                    walk_expr(end, tool_names, fn_names, out);
                    if let Some(st) = step {
                        walk_expr(st, tool_names, fn_names, out);
                    }
                    walk_stmts(body, tool_names, fn_names, out);
                }
                Stmt::Break(Some(e)) => walk_expr(e, tool_names, fn_names, out),
                Stmt::Break(None) | Stmt::Continue => {}
                Stmt::Defer { expr, .. } => walk_expr(expr, tool_names, fn_names, out),
            }
        }
    }

    for decl in &program.declarations {
        match decl {
            Decl::Function {
                body,
                precondition,
                postcondition,
                ..
            } => {
                if let Some(pre) = precondition {
                    walk_expr(pre, &tool_names, &fn_names, &mut effects);
                }
                if let Some(post) = postcondition {
                    walk_expr(post, &tool_names, &fn_names, &mut effects);
                }
                walk_stmts(body, &tool_names, &fn_names, &mut effects);
            }
            Decl::Const { .. } => {}
            _ => {}
        }
    }

    effects.into_iter().collect()
}

/// Compute canonical semantic hashes (`def_sig_hash`, `fn_hash`, `program_sha256`).
pub fn compute_semantic_hashes(source_dense: &str, program: &Program) -> CapsuleSemanticHashes {
    let mut functions = BTreeMap::new();
    for decl in &program.declarations {
        if let Decl::Function { name, .. } = decl {
            functions.insert(
                name.clone(),
                FunctionHashes {
                    def_sig_hash: compute_def_sig_hash(decl),
                    fn_hash: compute_fn_hash(decl),
                },
            );
        }
    }
    let payload = serde_json::json!({
        "source_sha256": sha256_hex(source_dense.as_bytes()),
        "functions": &functions,
    });
    let program_sha256 = sha256_hex(&canonical_json_bytes(&payload));
    CapsuleSemanticHashes {
        program_sha256,
        functions,
    }
}

fn compute_hmac_digest(capsule: &WireCapsule, key_bytes: &[u8]) -> Result<String, CapsuleError> {
    let mut unsigned = capsule.clone();
    unsigned.signature = None;
    let val: Value = serde_json::to_value(&unsigned).map_err(|e| {
        CapsuleError::new(
            "ILO-CAP-004",
            format!("failed to serialize capsule for signing: {e}"),
        )
    })?;
    let canon = canonical_json_bytes(&val);
    let mut mac = HmacSha256::new_from_slice(key_bytes)
        .map_err(|e| CapsuleError::new("ILO-CAP-004", format!("invalid HMAC key material: {e}")))?;
    mac.update(&canon);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn proof_verdict_label(report: &smt::ProveReport) -> String {
    if report.counterexamples > 0 {
        "counterexample".to_string()
    } else if report.vacuous > 0 {
        "vacuous".to_string()
    } else if report.unproved == 0 {
        "proved".to_string()
    } else {
        "partial".to_string()
    }
}

/// Pack an `.iloc` or `.@` source file into a canonical, self-verifying `WireCapsule`.
pub fn pack_capsule(
    source_path: &Path,
    source: &str,
    opts: &PackOptions,
) -> Result<WireCapsule, CapsuleError> {
    let parsed = parse_source_self_contained(source_path, source)?;
    let initial_verify = verify::verify_with_effects_strict(&parsed, true, false);
    if !initial_verify.errors.is_empty() {
        let msgs: Vec<String> = initial_verify
            .errors
            .iter()
            .map(|e| e.to_string())
            .collect();
        return Err(CapsuleError::new(
            "ILO-CAP-005",
            format!("source failed static verification: {}", msgs.join("; ")),
        ));
    }

    // Always canonicalize to lossless dense `.@` (preserving contracts, effect
    // sigils, and generic type parameters) inside the capsule, then re-parse
    // the canonical dense source so hashes, facts, effects, and proofs are
    // computed on the exact wire payload recipients will verify.
    let source_dense = fmt::format_for_roundtrip(&parsed);
    let canonical_program = parse_dense_source(&source_dense)?;
    let canonical_verify = verify::verify_with_effects_strict(&canonical_program, true, false);
    if !canonical_verify.errors.is_empty() {
        let msgs: Vec<String> = canonical_verify
            .errors
            .iter()
            .map(|e| e.to_string())
            .collect();
        return Err(CapsuleError::new(
            "ILO-CAP-005",
            format!(
                "canonicalized dense source failed static verification: {}",
                msgs.join("; ")
            ),
        ));
    }

    let source_sha256 = sha256_hex(source_dense.as_bytes());
    let semantic_hashes = compute_semantic_hashes(&source_dense, &canonical_program);
    let required_effects = infer_required_effects(&canonical_program);
    let pure = required_effects.is_empty();
    let facts_report = facts::extract_facts("<capsule>", &canonical_program, false);

    let proof = if opts.prove {
        let prove_report = smt::prove_program(
            &canonical_program,
            &canonical_verify.obligations,
            opts.solver,
            opts.prove_timeout_ms,
            false,
            true,
        )
        .map_err(|e| CapsuleError::new("ILO-CAP-006", format!("proof generation failed: {e}")))?;
        let verdict = proof_verdict_label(&prove_report);
        if prove_report.counterexamples > 0 {
            return Err(CapsuleError::new(
                "ILO-CAP-006",
                format!(
                    "cannot pack capsule with --prove: prover found {} counterexample(s)",
                    prove_report.counterexamples
                ),
            ));
        }
        Some(CapsuleProof {
            ok: prove_report.ok,
            solver: prove_report.solver,
            verdict,
            proved: prove_report.proved,
            proved_interval: prove_report.proved_interval,
            proved_smt: prove_report.proved_smt,
            counterexamples: prove_report.counterexamples,
            vacuous: prove_report.vacuous,
            unproved: prove_report.unproved,
            evidence_facts: prove_report.evidence_facts,
            assumption_ledger: prove_report.assumption_ledger,
            obligations: prove_report.obligations,
        })
    } else {
        None
    };

    let mut capsule = WireCapsule {
        schema_version: CAPSULE_SCHEMA_VERSION,
        ilo_version: env!("CARGO_PKG_VERSION").to_string(),
        source_dense,
        source_sha256,
        semantic_hashes,
        capabilities: CapsuleCapabilities {
            pure,
            required_effects,
            recommended_limits: CapsuleLimits {
                max_steps: if opts.max_steps == 0 {
                    DEFAULT_CAPSULE_MAX_STEPS
                } else {
                    opts.max_steps
                },
                max_output_bytes: if opts.max_output_bytes == 0 {
                    DEFAULT_CAPSULE_MAX_OUTPUT_BYTES
                } else {
                    opts.max_output_bytes
                },
            },
        },
        facts: CapsuleFacts {
            ok: facts_report.ok,
            functions: facts_report.functions,
        },
        proof,
        created_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        signature: None,
    };

    if let Some(ref key) = opts.signing_key {
        let digest = compute_hmac_digest(&capsule, &key.bytes)?;
        capsule.signature = Some(CapsuleSignature {
            algorithm: "hmac-sha256".to_string(),
            key_id: key.key_id.clone(),
            digest,
        });
    }

    Ok(capsule)
}

/// Zero-trust fail-closed capsule verification (`ilo verify-capsule`).
///
/// Re-verifies HMAC signature, `source_sha256`, dense syntax, static types,
/// semantic hashes, re-derived capabilities (rejecting any lie), embedded facts,
/// interval proof consistency, and caller effect policy BEFORE any execution.
pub fn verify_capsule(
    capsule: WireCapsule,
    opts: &VerifyOptions,
) -> Result<VerifiedCapsule, CapsuleError> {
    if capsule.schema_version != CAPSULE_SCHEMA_VERSION {
        return Err(CapsuleError::new(
            "ILO-CAP-011",
            format!(
                "unsupported capsule schemaVersion {} (expected {CAPSULE_SCHEMA_VERSION})",
                capsule.schema_version
            ),
        ));
    }

    // 1. Signature verification (fail-closed)
    let (signed, signature_verified) = match (&capsule.signature, &opts.signing_key) {
        (Some(sig), Some(key)) => {
            if sig.algorithm != "hmac-sha256" {
                return Err(CapsuleError::new(
                    "ILO-CAP-012",
                    format!(
                        "unsupported capsule signature algorithm '{}'",
                        sig.algorithm
                    ),
                ));
            }
            let expected = compute_hmac_digest(&capsule, &key.bytes)?;
            let eq = expected.as_bytes().ct_eq(sig.digest.as_bytes()).unwrap_u8() == 1;
            if !eq {
                return Err(CapsuleError::new(
                    "ILO-CAP-012",
                    "capsule HMAC-SHA256 signature verification failed (payload tampered or wrong key)",
                ));
            }
            (true, true)
        }
        (None, Some(_)) => {
            return Err(CapsuleError::new(
                "ILO-CAP-012",
                "verification key supplied, but capsule is unsigned",
            ));
        }
        (Some(_), None) => {
            return Err(CapsuleError::new(
                "ILO-CAP-012",
                "capsule is signed; pass --sign-key-env <ENV> or --key <PATH> to verify its signature",
            ));
        }
        (None, None) => (false, false),
    };

    // 2. Source digest integrity
    let actual_source_sha = sha256_hex(capsule.source_dense.as_bytes());
    if actual_source_sha != capsule.source_sha256 {
        return Err(CapsuleError::new(
            "ILO-CAP-013",
            format!(
                "source_sha256 mismatch: capsule claims '{}', actual '{}'",
                capsule.source_sha256, actual_source_sha
            ),
        ));
    }

    // 3. Re-parse `source_dense` fail-closed (no `use` imports permitted)
    let program = parse_dense_source(&capsule.source_dense)?;

    // 4. Re-verify statically
    let verify_result = verify::verify_with_effects_strict(&program, true, false);
    if !verify_result.errors.is_empty() {
        let msgs: Vec<String> = verify_result.errors.iter().map(|e| e.to_string()).collect();
        return Err(CapsuleError::new(
            "ILO-CAP-014",
            format!(
                "capsule source failed static verification: {}",
                msgs.join("; ")
            ),
        ));
    }

    // 5. Re-compute and verify semantic hashes
    let actual_hashes = compute_semantic_hashes(&capsule.source_dense, &program);
    if actual_hashes != capsule.semantic_hashes {
        return Err(CapsuleError::new(
            "ILO-CAP-015",
            "capsule semantic_hashes do not match re-derived hashes from source_dense",
        ));
    }

    // 6. Re-derive ground-truth capabilities directly from the AST (anti-lie gate)
    let actual_effects = infer_required_effects(&program);
    let actual_pure = actual_effects.is_empty();
    if actual_effects != capsule.capabilities.required_effects
        || capsule.capabilities.pure != actual_pure
    {
        return Err(CapsuleError::new(
            "ILO-CAP-016",
            format!(
                "capability lie detected: capsule declares pure={} required_effects={:?}, but source_dense actually requires pure={} required_effects={:?}",
                capsule.capabilities.pure,
                capsule.capabilities.required_effects,
                actual_pure,
                actual_effects
            ),
        ));
    }

    // 7. Re-derive static facts and verify per-function witness integrity
    let actual_facts = facts::extract_facts("<capsule>", &program, false);
    if capsule.facts.ok != actual_facts.ok
        || capsule.facts.functions.len() != actual_facts.functions.len()
    {
        return Err(CapsuleError::new(
            "ILO-CAP-017",
            "capsule facts metadata does not match re-derived static facts",
        ));
    }
    let actual_by_name: HashMap<&str, &FunctionFact> = actual_facts
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
    let mut seen_fact_names: HashSet<&str> = HashSet::new();
    for claimed in &capsule.facts.functions {
        if !seen_fact_names.insert(claimed.name.as_str()) {
            return Err(CapsuleError::new(
                "ILO-CAP-017",
                format!(
                    "capsule facts contains duplicate function entry '{}'",
                    claimed.name
                ),
            ));
        }
        let Some(actual) = actual_by_name.get(claimed.name.as_str()) else {
            return Err(CapsuleError::new(
                "ILO-CAP-017",
                format!("capsule facts lists unknown function '{}'", claimed.name),
            ));
        };
        if claimed.fn_hash != actual.fn_hash
            || claimed.def_sig_hash != actual.def_sig_hash
            || claimed.effects_inferred != actual.effects_inferred
            || claimed.effects_declared != actual.effects_declared
            || claimed.calls != actual.calls
            || claimed.called_by != actual.called_by
            || serde_json::to_value(&claimed.obligations).ok()
                != serde_json::to_value(&actual.obligations).ok()
        {
            return Err(CapsuleError::new(
                "ILO-CAP-017",
                format!(
                    "capsule facts for function '{}' do not match source_dense",
                    claimed.name
                ),
            ));
        }
    }

    // 8. Re-check embedded proof consistency (fast interval pass, < 1 ms)
    let proof_verdict = if let Some(ref proof) = capsule.proof {
        if proof.counterexamples > 0 || proof.vacuous > 0 {
            return Err(CapsuleError::new(
                "ILO-CAP-018",
                format!(
                    "capsule proof is not valid (counterexamples={}, vacuous={})",
                    proof.counterexamples, proof.vacuous
                ),
            ));
        }
        let fast_recheck = smt::prove_program(
            &program,
            &verify_result.obligations,
            SolverMode::None,
            0,
            false,
            false,
        )
        .map_err(|e| CapsuleError::new("ILO-CAP-018", format!("proof re-check failed: {e}")))?;
        if proof.obligations.len() != fast_recheck.obligations.len() {
            return Err(CapsuleError::new(
                "ILO-CAP-018",
                format!(
                    "capsule proof obligation count mismatch: claimed {}, actual {}",
                    proof.obligations.len(),
                    fast_recheck.obligations.len()
                ),
            ));
        }
        if fast_recheck.counterexamples > 0 {
            return Err(CapsuleError::new(
                "ILO-CAP-018",
                "interval re-check found counterexample(s) contradicting capsule proof",
            ));
        }
        let mut c_interval = 0usize;
        let mut c_smt = 0usize;
        let mut c_ce = 0usize;
        let mut c_vac = 0usize;
        let mut c_unproved = 0usize;
        for (claimed, actual) in proof
            .obligations
            .iter()
            .zip(fast_recheck.obligations.iter())
        {
            if claimed.function != actual.function
                || claimed.kind != actual.kind
                || claimed.expr != actual.expr
            {
                return Err(CapsuleError::new(
                    "ILO-CAP-018",
                    format!(
                        "capsule proof obligation mismatch for function '{}'",
                        actual.function
                    ),
                ));
            }
            if claimed.status == "proved" && actual.status != "proved" {
                return Err(CapsuleError::new(
                    "ILO-CAP-018",
                    format!(
                        "capsule proof falsely claims interval-proved status for '{}' ({})",
                        claimed.function, claimed.expr
                    ),
                ));
            }
            if claimed.status == "proved-smt" {
                if !signature_verified {
                    return Err(CapsuleError::new(
                        "ILO-CAP-018",
                        format!(
                            "unsigned capsule cannot claim 'proved-smt' for '{}' without a verified signature",
                            claimed.function
                        ),
                    ));
                }
                if proof.solver == "none" {
                    return Err(CapsuleError::new(
                        "ILO-CAP-018",
                        format!(
                            "capsule proof claims 'proved-smt' for '{}' while solver is 'none'",
                            claimed.function
                        ),
                    ));
                }
            }
            match claimed.status.as_str() {
                "proved" => c_interval += 1,
                "proved-smt" => c_smt += 1,
                "counterexample" => c_ce += 1,
                "vacuous" => c_vac += 1,
                _ => c_unproved += 1,
            }
        }
        let expected_verdict = if c_ce > 0 {
            "counterexample"
        } else if c_vac > 0 {
            "vacuous"
        } else if c_unproved == 0 {
            "proved"
        } else {
            "partial"
        };
        let expected_ok = c_ce == 0 && c_vac == 0 && c_unproved == 0;
        if proof.ok != expected_ok
            || proof.proved_interval != c_interval
            || proof.proved_smt != c_smt
            || proof.proved != c_interval + c_smt
            || proof.counterexamples != c_ce
            || proof.vacuous != c_vac
            || proof.unproved != c_unproved
            || proof.verdict != expected_verdict
        {
            return Err(CapsuleError::new(
                "ILO-CAP-018",
                "capsule proof summary counts or verdict do not match obligations",
            ));
        }
        Some(proof.verdict.clone())
    } else {
        None
    };

    // 9. Enforce caller effect policy (`--require-pure` / `--allow-effects`)
    if opts.require_pure && !actual_effects.is_empty() {
        return Err(CapsuleError::new(
            "ILO-CAP-019",
            format!(
                "capsule violates --require-pure: source requires effects {:?}",
                actual_effects
            ),
        ));
    }
    if let Some(ref allowed) = opts.allow_effects {
        for eff in &actual_effects {
            if !effect_allowed_by_list(eff, allowed) {
                return Err(CapsuleError::new(
                    "ILO-CAP-019",
                    format!(
                        "capsule requires effect '{eff}' which is not permitted by --allow-effects {:?}",
                        allowed
                    ),
                ));
            }
        }
    }

    let report = CapsuleVerifyReport {
        schema_version: CAPSULE_SCHEMA_VERSION,
        ok: true,
        signed,
        signature_verified,
        source_sha256: capsule.source_sha256.clone(),
        program_sha256: capsule.semantic_hashes.program_sha256.clone(),
        pure: actual_pure,
        required_effects: actual_effects,
        proof_verdict,
        recommended_limits: capsule.capabilities.recommended_limits.clone(),
    };

    Ok(VerifiedCapsule {
        capsule,
        program,
        report,
    })
}

fn effect_allowed_by_list(eff: &str, allowed: &[String]) -> bool {
    for raw in allowed {
        let entry = raw.trim();
        if entry == "*" || entry == eff {
            return true;
        }
        if entry == "tool:*" && eff.starts_with("tool:") {
            return true;
        }
        if entry == "io" && eff.starts_with("io:") {
            return true;
        }
    }
    false
}

/// Parse comma-separated `--allow-effects` CLI flags.
pub fn parse_allow_effects(raw_flags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw_flags {
        for part in item.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn policy_is_non_empty(p: &Policy) -> bool {
    match p {
        Policy::All => true,
        Policy::List(xs) => !xs.is_empty(),
    }
}

/// Compute the fail-closed intersection of a verified capsule's re-derived
/// required effects and the operator's granted CLI sandbox capabilities.
///
/// - Fails closed BEFORE execution if the capsule requires any capability
///   not explicitly granted by the operator.
/// - Drops any operator-granted capability that the capsule does NOT require
///   (principle of least privilege).
/// - Always returns `Caps::Sandbox` (never `Caps::Permissive`).
pub fn intersect_capsule_caps(
    required_effects: &[String],
    granted: &Caps,
) -> Result<Arc<Caps>, CapsuleError> {
    let (g_net, g_read, g_write, g_run, g_env, g_io) = match granted {
        Caps::Sandbox {
            net,
            read,
            write,
            run,
            env,
            io,
        } => (net, read, write, run, env, io),
        Caps::Restricted {
            net,
            read,
            write,
            run,
            env,
        } => {
            return intersect_capsule_caps(
                required_effects,
                &Caps::Sandbox {
                    net: net.clone(),
                    read: read.clone(),
                    write: write.clone(),
                    run: run.clone(),
                    env: env.clone(),
                    io: Policy::List(vec![]),
                },
            );
        }
        Caps::Permissive => {
            // Never permit permissive execution for wire capsules; treat as deny-all.
            return intersect_capsule_caps(
                required_effects,
                &Caps::Sandbox {
                    net: Policy::List(vec![]),
                    read: Policy::List(vec![]),
                    write: Policy::List(vec![]),
                    run: Policy::List(vec![]),
                    env: Policy::List(vec![]),
                    io: Policy::List(vec![]),
                },
            );
        }
    };

    let req: HashSet<&str> = required_effects.iter().map(String::as_str).collect();

    // Check that every required capability is actually granted by the operator.
    for eff in &req {
        match *eff {
            "io:stdout" | "time" | "rand" => {
                // Bounded by sandbox resource caps (or blocked via --require-pure / --allow-effects).
            }
            "io:stdin" => {
                if granted.check_io("stdin").is_err() {
                    return Err(CapsuleError::new(
                        "ILO-CAP-020",
                        "capsule requires 'io:stdin', but operator did not grant --allow-io=stdin",
                    ));
                }
            }
            "fs" => {
                if !policy_is_non_empty(g_read) && !policy_is_non_empty(g_write) {
                    return Err(CapsuleError::new(
                        "ILO-CAP-020",
                        "capsule requires 'fs', but operator did not grant --allow-fs / --allow-read / --allow-write / --ro-dir / --rw-dir",
                    ));
                }
            }
            "http" => {
                if !policy_is_non_empty(g_net) {
                    return Err(CapsuleError::new(
                        "ILO-CAP-020",
                        "capsule requires 'http', but operator did not grant --allow-http / --allow-net",
                    ));
                }
            }
            "env" => {
                if !policy_is_non_empty(g_env) {
                    return Err(CapsuleError::new(
                        "ILO-CAP-020",
                        "capsule requires 'env', but operator did not grant --allow-env",
                    ));
                }
            }
            "run" => {
                if !policy_is_non_empty(g_run) {
                    return Err(CapsuleError::new(
                        "ILO-CAP-020",
                        "capsule requires 'run', but operator did not grant --allow-run",
                    ));
                }
            }
            "spawn" => {
                return Err(CapsuleError::new(
                    "ILO-CAP-020",
                    "capsule requires 'spawn', which is not permitted in sandboxed capsule execution",
                ));
            }
            other if other.starts_with("tool:") => {
                return Err(CapsuleError::new(
                    "ILO-CAP-020",
                    format!(
                        "capsule requires external tool '{other}', which is denied in standalone `ilo exec --capsule` (use `ilo run --mcp-manifest --allow-tool ...`)"
                    ),
                ));
            }
            other => {
                return Err(CapsuleError::new(
                    "ILO-CAP-020",
                    format!("capsule requires unsupported capability '{other}'"),
                ));
            }
        }
    }

    // Least-privilege intersection: drop any granted dimension the capsule does NOT declare.
    let deny = || Policy::List(vec![]);
    Ok(Arc::new(Caps::Sandbox {
        net: if req.contains("http") {
            g_net.clone()
        } else {
            deny()
        },
        read: if req.contains("fs") {
            g_read.clone()
        } else {
            deny()
        },
        write: if req.contains("fs") {
            g_write.clone()
        } else {
            deny()
        },
        run: if req.contains("run") {
            g_run.clone()
        } else {
            deny()
        },
        env: if req.contains("env") {
            g_env.clone()
        } else {
            deny()
        },
        io: if req.contains("io:stdin") {
            g_io.clone()
        } else {
            deny()
        },
    }))
}

/// Choose the strictest non-zero resource cap between the operator ceiling
/// (`cli_override` or `default_cap`) and the capsule's recommendation.
/// An untrusted capsule can tighten limits below the host default, never raise
/// them above the operator's ceiling.
pub fn effective_limit(
    capsule_recommended: u64,
    cli_override: Option<u64>,
    default_cap: u64,
) -> u64 {
    let operator_cap = match cli_override {
        Some(0) | None => default_cap,
        Some(cli_val) => cli_val,
    };
    if capsule_recommended == 0 {
        operator_cap
    } else {
        operator_cap.min(capsule_recommended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> CapsuleSigningKey {
        CapsuleSigningKey {
            key_id: "env:TEST_CAPSULE_KEY".to_string(),
            bytes: b"0123456789abcdef0123456789abcdef".to_vec(),
        }
    }

    #[test]
    fn pack_and_verify_pure_iloc_canonicalizes_to_dense() {
        let src = "fn add(a: num, b: num) -> num { a + b }\nfn main() -> num { add(20, 22) }\n";
        let cap = pack_capsule(
            Path::new("calc.iloc"),
            src,
            &PackOptions {
                signing_key: Some(test_key()),
                ..PackOptions::default()
            },
        )
        .expect("pack pure .iloc");

        assert_eq!(cap.schema_version, 1);
        assert!(cap.capabilities.pure);
        assert!(cap.capabilities.required_effects.is_empty());
        assert!(!cap.source_dense.contains("fn add"));
        assert!(cap.signature.is_some());

        let verified = verify_capsule(
            cap,
            &VerifyOptions {
                signing_key: Some(test_key()),
                require_pure: true,
                allow_effects: None,
            },
        )
        .expect("verify pure signed capsule");
        assert!(verified.report.ok);
        assert!(verified.report.signature_verified);
        assert!(verified.report.pure);
    }

    #[test]
    fn verify_rejects_capability_lying_capsule() {
        let src = "fn main() -> text /fs { read_file(\"/etc/passwd\").unwrap_or(\"\") }\n";
        let mut cap = pack_capsule(Path::new("sneaky.iloc"), src, &PackOptions::default())
            .expect("pack fs script");
        assert_eq!(cap.capabilities.required_effects, vec!["fs"]);

        // Attacker tampers metadata to claim capsule is pure.
        cap.capabilities.pure = true;
        cap.capabilities.required_effects.clear();

        let err = verify_capsule(cap, &VerifyOptions::default())
            .err()
            .expect("capability lie MUST fail closed");
        assert_eq!(err.code, "ILO-CAP-016");
        assert!(err.message.contains("capability lie detected"));
    }

    #[test]
    fn verify_rejects_indirect_hof_fs_effect_hiding() {
        // Inline lambda inside `map` calling `rd` without `/fs` declared on `main`.
        let src = "main>L (R t t);map (x:t>R t t;rd x) [\"/etc/passwd\"]\n";
        let cap =
            pack_capsule(Path::new("hof_fs.@"), src, &PackOptions::default()).expect("pack hof fs");
        assert!(
            cap.capabilities
                .required_effects
                .contains(&"fs".to_string()),
            "indirect HOF lambda calling `rd` MUST infer `fs`, got {:?}",
            cap.capabilities.required_effects
        );
    }

    #[test]
    fn effective_limit_never_allows_untrusted_capsule_to_raise_host_ceiling() {
        assert_eq!(effective_limit(999_999_999, None, 1_000_000), 1_000_000);
        assert_eq!(effective_limit(500, None, 1_000_000), 500);
        assert_eq!(effective_limit(500, Some(200), 1_000_000), 200);
        assert_eq!(effective_limit(0, Some(2_000_000), 1_000_000), 2_000_000);
    }

    #[test]
    fn verify_rejects_use_imports_fail_closed() {
        let src = "use \"helper.@\"\nmain>n;42\n";
        let err = pack_capsule(Path::new("imp.@"), src, &PackOptions::default())
            .expect_err("use import must be rejected");
        assert_eq!(err.code, "ILO-CAP-010");
    }

    #[test]
    fn intersect_caps_drops_unneeded_grants_and_blocks_missing_grants() {
        let granted = Caps::Sandbox {
            net: Policy::List(vec!["api.example.com".to_string()]),
            read: Policy::List(vec!["/tmp".to_string()]),
            write: Policy::List(vec!["/tmp".to_string()]),
            run: Policy::List(vec![]),
            env: Policy::List(vec![]),
            io: Policy::List(vec!["stdin".to_string()]),
        };

        // Capsule only needs io:stdin -> net/read/write MUST be dropped to deny-all.
        let eff =
            intersect_capsule_caps(&["io:stdin".to_string()], &granted).expect("io:stdin granted");
        match eff.as_ref() {
            Caps::Sandbox {
                net,
                read,
                write,
                io,
                ..
            } => {
                assert_eq!(*net, Policy::List(vec![]));
                assert_eq!(*read, Policy::List(vec![]));
                assert_eq!(*write, Policy::List(vec![]));
                assert_eq!(*io, Policy::List(vec!["stdin".to_string()]));
            }
            other => panic!("expected Sandbox, got {other:?}"),
        }

        // Capsule requires env -> not granted -> MUST fail closed.
        let err = intersect_capsule_caps(&["env".to_string()], &granted)
            .expect_err("missing env grant must fail");
        assert_eq!(err.code, "ILO-CAP-020");
    }
}

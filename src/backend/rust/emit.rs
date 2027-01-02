//! AST-to-Rust emitter for typed `ilo` programs (`ilo build --rs`).
//!
//! Features:
//! - Sound static `i64` specialization (via `int_spec`) for bounded non-recursive
//!   numeric helpers and literal-bound `@i a..b` loops, with automatic `i64 -> f64`
//!   promotion at mixed/float boundaries.
//! - Zero-allocation `prnt-u32-le` row-buffer fusion (`row=[]; @x a..b { row=+=row expr }; prnt-u32-le row`).
//! - General-purpose types & control flow: `type` records, `.field` / `.?field`,
//!   `with` updates, `{a;b}=rec` destructuring, `O` Optional (`nil`, `??`),
//!   `R` Result (`~`, `^`, `!`, `!!`), `Match` statements & expressions,
//!   `M` Maps (`mmap`/`mget`/`mget-or`/`mset`/`mhas`/`mkeys`/`mvals`/`mdel`),
//!   core text/list/fs builtins, and HOFs (`map`/`flt`/`fld`/`flatmap`) with
//!   both named function references and `MakeClosure` lambdas.
//! - Fails closed with [`BackendError::UnsupportedFeature`] on any construct
//!   outside the supported subset (tools, sum types, dynamic `Any`, non-`/io`/`/fs` effects).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::ast::{
    BinOp, Decl, Effect, Expr, Literal, MatchArm, Pattern, Program, Spanned, Stmt, Type, UnaryOp,
    UnwrapMode,
};
use crate::backend::BackendError;
use crate::backend::rust::int_spec::{self, IntSpecPlan};

const BACKEND: &str = "rust";

#[derive(Debug, Clone, PartialEq, Eq)]
enum RustTy {
    /// Statically specialized 64-bit signed integer (provably exact & bounded).
    Int,
    /// Standard IEEE 754 `f64` number.
    Num,
    Bool,
    Text,
    List(Box<RustTy>),
    /// Empty list literal `[]` before its element type is constrained.
    ListUnknown,
    Record(String),
    Optional(Box<RustTy>),
    /// Bare `nil` before its inner type is constrained.
    NilUnknown,
    Result(Box<RustTy>, Box<RustTy>),
    /// `Ok(x)` or `Err(e)` where one side is inferred from expected/fn_ret.
    Map(Box<RustTy>, Box<RustTy>),
    /// Empty `mmap` before its key/value types are constrained.
    MapUnknown,
}

impl RustTy {
    fn from_ast(ty: &Type, record_names: &HashSet<String>) -> Result<Self, BackendError> {
        match ty {
            Type::Number | Type::U32 | Type::U64 | Type::I64 => Ok(RustTy::Num),
            Type::Bool => Ok(RustTy::Bool),
            Type::Text => Ok(RustTy::Text),
            Type::List(inner) => Ok(RustTy::List(Box::new(Self::from_ast(inner, record_names)?))),
            Type::Optional(inner) => Ok(RustTy::Optional(Box::new(Self::from_ast(
                inner,
                record_names,
            )?))),
            Type::Result(ok, err) => Ok(RustTy::Result(
                Box::new(Self::from_ast(ok, record_names)?),
                Box::new(Self::from_ast(err, record_names)?),
            )),
            Type::Map(k, v) => {
                let rk = Self::from_ast(k, record_names)?;
                if !rk.is_ord_map_key() {
                    return Err(unsupported(format!("map_key_type:{k:?}")));
                }
                let rv = Self::from_ast(v, record_names)?;
                Ok(RustTy::Map(Box::new(rk), Box::new(rv)))
            }
            Type::Named(name) if record_names.contains(name) => Ok(RustTy::Record(name.clone())),
            other => Err(unsupported(format!("type:{other:?}"))),
        }
    }

    fn is_ord_map_key(&self) -> bool {
        matches!(self, RustTy::Text | RustTy::Int | RustTy::Bool)
    }

    fn is_numeric(&self) -> bool {
        matches!(self, RustTy::Int | RustTy::Num)
    }

    fn rust_type_str(&self) -> Result<String, BackendError> {
        match self {
            RustTy::Int => Ok("i64".to_string()),
            RustTy::Num => Ok("f64".to_string()),
            RustTy::Bool => Ok("bool".to_string()),
            RustTy::Text => Ok("String".to_string()),
            RustTy::List(inner) => Ok(format!("Vec<{}>", inner.rust_type_str()?)),
            RustTy::ListUnknown => Ok("Vec<f64>".to_string()),
            RustTy::Record(name) => Ok(type_ident(name)),
            RustTy::Optional(inner) => Ok(format!("Option<{}>", inner.rust_type_str()?)),
            RustTy::NilUnknown => Ok("Option<f64>".to_string()),
            RustTy::Result(ok, err) => Ok(format!(
                "Result<{}, {}>",
                ok.rust_type_str()?,
                err.rust_type_str()?
            )),
            RustTy::Map(k, v) => Ok(format!(
                "std::collections::BTreeMap<{}, {}>",
                k.rust_type_str()?,
                v.rust_type_str()?
            )),
            RustTy::MapUnknown => Ok("std::collections::BTreeMap<String, f64>".to_string()),
        }
    }

    fn is_copy(&self) -> bool {
        matches!(self, RustTy::Int | RustTy::Num | RustTy::Bool)
    }

    fn default_expr(&self, records: &HashMap<String, RecordDef>) -> Result<String, BackendError> {
        match self {
            RustTy::Int => Ok("0_i64".to_string()),
            RustTy::Num => Ok("0.0_f64".to_string()),
            RustTy::Bool => Ok("false".to_string()),
            RustTy::Text => Ok("String::new()".to_string()),
            RustTy::List(_) | RustTy::ListUnknown => Ok("Vec::new()".to_string()),
            RustTy::Optional(_) | RustTy::NilUnknown => Ok("None".to_string()),
            RustTy::Result(ok, _) => Ok(format!("Ok({})", ok.default_expr(records)?)),
            RustTy::Map(_, _) | RustTy::MapUnknown => {
                Ok("std::collections::BTreeMap::new()".to_string())
            }
            RustTy::Record(name) => {
                let def = records
                    .get(name)
                    .ok_or_else(|| unsupported(format!("unknown_record:{name}")))?;
                let mut fields = Vec::with_capacity(def.fields.len());
                for (fname, fty) in &def.fields {
                    fields.push(format!(
                        "{}: {}",
                        field_ident(fname),
                        fty.default_expr(records)?
                    ));
                }
                Ok(format!("{} {{ {} }}", type_ident(name), fields.join(", ")))
            }
        }
    }
}

fn unsupported(feature: impl Into<String>) -> BackendError {
    BackendError::UnsupportedFeature {
        feature: feature.into(),
        backend: BACKEND,
    }
}

/// Collision-free identifier mangling (`_` → `__`, `-` → `_h`).
fn mangle_ident(prefix: &str, name: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + name.len() + 4);
    out.push_str(prefix);
    for ch in name.chars() {
        match ch {
            '_' => out.push_str("__"),
            '-' => out.push_str("_h"),
            c if c.is_ascii_alphanumeric() => out.push(c),
            c => {
                let _ = write!(out, "_u{:x}_", c as u32);
            }
        }
    }
    out
}

fn fn_ident(name: &str) -> String {
    mangle_ident("ilo_fn_", name)
}

fn var_ident(name: &str) -> String {
    mangle_ident("v_", name)
}

fn type_ident(name: &str) -> String {
    mangle_ident("IloTy_", name)
}

fn field_ident(name: &str) -> String {
    mangle_ident("f_", name)
}

#[derive(Debug, Clone)]
struct RecordDef {
    name: String,
    fields: Vec<(String, RustTy)>,
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<(String, RustTy)>,
    ret: RustTy,
    uses_io: bool,
}

struct LambdaDecl<'a> {
    params: &'a [crate::ast::Param],
    return_type: &'a Type,
    body: &'a [Spanned<Stmt>],
    uses_io: bool,
}

/// Emit a complete, standalone Rust source file for `program` with entry `entry`.
pub fn emit_program(program: &Program, entry: &str) -> Result<String, BackendError> {
    let mut record_names: HashSet<String> = HashSet::new();
    for decl in &program.declarations {
        if let Decl::TypeDef { name, .. } = decl {
            record_names.insert(name.clone());
        }
    }

    let mut records: HashMap<String, RecordDef> = HashMap::new();
    let mut record_order: Vec<String> = Vec::new();
    for decl in &program.declarations {
        if let Decl::TypeDef { name, fields, .. } = decl {
            let mut r_fields = Vec::with_capacity(fields.len());
            for f in fields {
                r_fields.push((f.name.clone(), RustTy::from_ast(&f.ty, &record_names)?));
            }
            records.insert(
                name.clone(),
                RecordDef {
                    name: name.clone(),
                    fields: r_fields,
                },
            );
            record_order.push(name.clone());
        }
    }

    let int_plan: IntSpecPlan = int_spec::analyze_program(program, entry);

    let mut fn_sigs: HashMap<String, FnSig> = HashMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    let mut fn_bodies: HashMap<String, &Vec<Spanned<Stmt>>> = HashMap::new();
    let mut lambda_decls: HashMap<String, LambdaDecl<'_>> = HashMap::new();

    for decl in &program.declarations {
        match decl {
            Decl::Function {
                name,
                type_params,
                params,
                return_type,
                effect_set,
                effect_sigils,
                body,
                ..
            } => {
                if !type_params.is_empty() {
                    return Err(unsupported(format!("generic_fn:{name}")));
                }
                if effect_set.is_some() {
                    return Err(unsupported(format!("effect_set:{name}")));
                }
                for eff in effect_sigils {
                    if !matches!(eff, Effect::Io | Effect::Fs) {
                        return Err(unsupported(format!("effect:{eff}")));
                    }
                }
                let direct_io = effect_sigils.contains(&Effect::Io) || body_calls_io_builtin(body);
                // Lifted inline lambdas (`__lit_N`) may carry `Type::Any` on
                // untyped brace-lambda parameters, return types, or trailing
                // capture parameters; monomorphize them at their HOF call site.
                if name.starts_with("__lit_")
                    && (params.iter().any(|p| p.ty == Type::Any) || *return_type == Type::Any)
                {
                    lambda_decls.insert(
                        name.clone(),
                        LambdaDecl {
                            params,
                            return_type,
                            body,
                            uses_io: direct_io,
                        },
                    );
                    continue;
                }
                let specialize_params = int_plan.int_params.contains(name);
                let specialize_ret = int_plan.int_return.contains(name);
                let mut r_params = Vec::with_capacity(params.len());
                for p in params {
                    let ty = if specialize_params && p.ty == Type::Number {
                        RustTy::Int
                    } else {
                        RustTy::from_ast(&p.ty, &record_names)?
                    };
                    r_params.push((p.name.clone(), ty));
                }
                let r_ret = if specialize_ret && *return_type == Type::Number {
                    RustTy::Int
                } else {
                    RustTy::from_ast(return_type, &record_names)?
                };
                fn_sigs.insert(
                    name.clone(),
                    FnSig {
                        params: r_params,
                        ret: r_ret,
                        uses_io: direct_io,
                    },
                );
                fn_order.push(name.clone());
                fn_bodies.insert(name.clone(), body);
            }
            Decl::TypeDef { .. }
            | Decl::Const { .. }
            | Decl::VersionPragma { .. }
            | Decl::Test { .. }
            | Decl::Use { .. }
            | Decl::Alias { .. } => {}
            Decl::Tool { name, .. } => return Err(unsupported(format!("tool:{name}"))),
            Decl::SumType { name, .. } => return Err(unsupported(format!("sum_type:{name}"))),
            Decl::Error { .. } => return Err(unsupported("parse_error")),
        }
    }

    if !fn_sigs.contains_key(entry) {
        return Err(BackendError::CodegenFailed {
            code: "ILO-E801",
            message: format!("entry function '{entry}' not found"),
            span: None,
        });
    }

    // Propagate `uses_io` transitively through user function calls (including HOF callbacks
    // and lifted `__lit_N` lambdas).
    loop {
        let mut changed = false;
        let mut io_fns: HashSet<String> = fn_sigs
            .iter()
            .filter(|(_, s)| s.uses_io)
            .map(|(k, _)| k.clone())
            .collect();
        for (lname, ld) in &lambda_decls {
            if ld.uses_io {
                io_fns.insert(lname.clone());
            }
        }
        for ld in lambda_decls.values_mut() {
            if !ld.uses_io && body_calls_any(ld.body, &io_fns) {
                ld.uses_io = true;
                changed = true;
            }
        }
        for name in &fn_order {
            if fn_sigs[name].uses_io {
                continue;
            }
            if body_calls_any(fn_bodies[name], &io_fns) {
                fn_sigs.get_mut(name).unwrap().uses_io = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let io_fns: HashSet<String> = fn_sigs
        .iter()
        .filter(|(_, s)| s.uses_io)
        .map(|(k, _)| k.clone())
        .chain(["prnt".to_string(), "prnt-u32-le".to_string()])
        .collect();

    let mut out = String::with_capacity(12288);
    out.push_str("// Generated by `ilo build --rs`\n");
    out.push_str("#![allow(unused_variables, unused_mut, unused_parens, dead_code, unreachable_code, non_camel_case_types, non_snake_case, clippy::all)]\n\n");
    out.push_str("use std::io::Write as _;\n\n");

    emit_runtime_helpers(&mut out);

    // Emit user-defined record structs + `__IloDisplay` impls.
    for rname in &record_order {
        let def = &records[rname];
        let sname = type_ident(rname);
        out.push_str("#[derive(Debug, Clone, PartialEq)]\n");
        let _ = writeln!(out, "struct {sname} {{");
        for (fname, fty) in &def.fields {
            let _ = writeln!(out, "    {}: {},", field_ident(fname), fty.rust_type_str()?);
        }
        out.push_str("}\n\n");

        // Sort fields lexicographically to match `Value::Record` Display byte-for-byte.
        let mut sorted: Vec<&str> = def.fields.iter().map(|(f, _)| f.as_str()).collect();
        sorted.sort();
        let _ = writeln!(out, "impl __IloDisplay for {sname} {{");
        out.push_str("    fn ilo_fmt(&self) -> String {\n");
        let _ = writeln!(
            out,
            "        let mut s = String::from(\"{} {{\");",
            def.name
        );
        for (i, fname) in sorted.iter().enumerate() {
            if i > 0 {
                out.push_str("        s.push_str(\", \");\n");
            }
            let _ = writeln!(
                out,
                "        s.push_str(\"{fname}: \"); s.push_str(&self.{}.ilo_fmt());",
                field_ident(fname)
            );
        }
        out.push_str("        s.push('}');\n        s\n    }\n}\n\n");
    }

    let empty_int_locals: HashSet<String> = HashSet::new();
    for name in &fn_order {
        let sig = &fn_sigs[name];
        let body = fn_bodies[name];
        let fn_int_locals = int_plan.int_locals.get(name).unwrap_or(&empty_int_locals);
        let mut emitter = FnEmitter {
            fn_sigs: &fn_sigs,
            lambda_decls: &lambda_decls,
            records: &records,
            record_names: &record_names,
            io_fns: &io_fns,
            int_locals: fn_int_locals,
            program_uses_atan2: int_plan.program_uses_atan2,
            fn_ret: sig.ret.clone(),
            uses_io: sig.uses_io,
            scopes: vec![HashMap::new()],
            tmp_counter: 0,
        };
        for (pname, pty) in &sig.params {
            emitter.scopes[0].insert(pname.clone(), pty.clone());
        }

        if name != entry {
            out.push_str("#[inline(always)]\n");
        }
        let _ = write!(out, "fn {}(", fn_ident(name));
        let mut first_param = true;
        if sig.uses_io {
            out.push_str("__ilo_out: &mut __IloOut<'_>");
            first_param = false;
        }
        for (pname, pty) in &sig.params {
            if !first_param {
                out.push_str(", ");
            }
            first_param = false;
            let _ = write!(out, "mut {}: {}", var_ident(pname), pty.rust_type_str()?);
        }
        let _ = writeln!(out, ") -> {} {{", sig.ret.rust_type_str()?);
        let body_code = emitter.emit_stmts(body, TailMode::Return, 1)?;
        out.push_str(&body_code);
        out.push_str("}\n\n");
    }

    emit_entry_main(&mut out, entry, &fn_sigs[entry], fn_bodies[entry])?;
    Ok(out)
}

fn emit_runtime_helpers(out: &mut String) {
    out.push_str(
        r#"#[inline(always)]
fn __ilo_div(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        eprintln!("runtime error[ILO-R003]: division by zero: {}/{}", a, b);
        std::process::exit(1);
    }
    a / b
}

#[inline(always)]
fn __ilo_fdiv(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        eprintln!("runtime error[ILO-R003]: division by zero: {}//{}", a, b);
        std::process::exit(1);
    }
    (a / b).floor()
}

#[inline(always)]
fn __ilo_ifdiv(a: i64, b: i64) -> i64 {
    if b == 0 {
        eprintln!("runtime error[ILO-R003]: division by zero: {}//{}", a, b);
        std::process::exit(1);
    }
    if b > 0 {
        a.div_euclid(b)
    } else {
        let q = a / b;
        let r = a % b;
        if r > 0 { q - 1 } else { q }
    }
}

#[inline(always)]
fn __ilo_imod(a: i64, b: i64) -> i64 {
    if b == 0 {
        eprintln!("runtime error[ILO-R003]: modulo by zero: {} % {}", a, b);
        std::process::exit(1);
    }
    a % b
}

#[inline(always)]
fn __ilo_mod(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        eprintln!("runtime error[ILO-R003]: modulo by zero: {} % {}", a, b);
        std::process::exit(1);
    }
    if a.fract() == 0.0
        && b.fract() == 0.0
        && a.abs() < 9_007_199_254_740_992.0
        && b.abs() < 9_007_199_254_740_992.0
    {
        let r = ((a as i64) % (b as i64)) as f64;
        r.copysign(a)
    } else {
        a % b
    }
}

#[inline(always)]
fn __ilo_clamp(x: f64, lo: f64, hi: f64) -> f64 {
    x.min(hi).max(lo)
}

#[inline(always)]
fn __ilo_iclamp(x: i64, lo: i64, hi: i64) -> i64 {
    x.min(hi).max(lo)
}

#[inline(always)]
fn __ilo_fmt_num(n: f64) -> String {
    if n.is_finite() && n == (n as i64) as f64 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

trait __IloDisplay {
    fn ilo_fmt(&self) -> String;
}

impl __IloDisplay for i64 {
    #[inline(always)]
    fn ilo_fmt(&self) -> String {
        format!("{}", *self)
    }
}

impl __IloDisplay for f64 {
    #[inline(always)]
    fn ilo_fmt(&self) -> String {
        __ilo_fmt_num(*self)
    }
}

impl __IloDisplay for bool {
    #[inline(always)]
    fn ilo_fmt(&self) -> String {
        if *self { "true".to_string() } else { "false".to_string() }
    }
}

impl __IloDisplay for String {
    #[inline(always)]
    fn ilo_fmt(&self) -> String {
        self.clone()
    }
}

impl<T: __IloDisplay> __IloDisplay for Vec<T> {
    fn ilo_fmt(&self) -> String {
        let mut s = String::from("[");
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&item.ilo_fmt());
        }
        s.push(']');
        s
    }
}

impl<T: __IloDisplay> __IloDisplay for Option<T> {
    fn ilo_fmt(&self) -> String {
        match self {
            Some(v) => v.ilo_fmt(),
            None => "nil".to_string(),
        }
    }
}

impl<T: __IloDisplay, E: __IloDisplay> __IloDisplay for Result<T, E> {
    fn ilo_fmt(&self) -> String {
        match self {
            Ok(v) => format!("~{}", v.ilo_fmt()),
            Err(e) => format!("^{}", e.ilo_fmt()),
        }
    }
}

impl<K: __IloDisplay, V: __IloDisplay> __IloDisplay for std::collections::BTreeMap<K, V> {
    fn ilo_fmt(&self) -> String {
        let mut s = String::from("{");
        for (i, (k, v)) in self.iter().enumerate() {
            if i > 0 {
                s.push_str("; ");
            }
            s.push_str(&k.ilo_fmt());
            s.push_str(": ");
            s.push_str(&v.ilo_fmt());
        }
        s.push('}');
        s
    }
}

struct __IloOut<'a> {
    stdout: std::io::StdoutLock<'a>,
    buf: Vec<u8>,
}

impl<'a> __IloOut<'a> {
    #[inline(always)]
    fn new(stdout: std::io::StdoutLock<'a>) -> Self {
        Self {
            stdout,
            buf: Vec::with_capacity(65536),
        }
    }

    #[inline(always)]
    fn flush(&mut self) {
        if !self.buf.is_empty() {
            if let Err(e) = self.stdout.write_all(&self.buf) {
                eprintln!("runtime error[ILO-R019]: stdout write: {}", e);
                std::process::exit(1);
            }
            self.buf.clear();
        }
    }

    #[inline(always)]
    fn maybe_flush(&mut self) {
        if self.buf.len() >= 61440 {
            self.flush();
        }
    }
}

#[inline(always)]
fn __ilo_len_f64(xs: &[f64]) -> f64 {
    xs.len() as f64
}

#[inline(always)]
fn __ilo_sum_f64(xs: &[f64]) -> f64 {
    xs.iter().copied().sum::<f64>()
}

#[inline(always)]
fn __ilo_prnt<T: __IloDisplay>(out: &mut __IloOut<'_>, v: T) -> T {
    let _ = writeln!(&mut out.buf, "{}", v.ilo_fmt());
    out.maybe_flush();
    v
}

#[inline(always)]
fn __ilo_prnt_u32_le(out: &mut __IloOut<'_>, xs: &[f64]) -> f64 {
    out.buf.reserve(xs.len() * 4);
    for &n in xs {
        out.buf.extend_from_slice(&(n as u32).to_le_bytes());
    }
    out.maybe_flush();
    (xs.len() * 4) as f64
}

#[inline(always)]
fn __ilo_prnt_u32_le_i64(out: &mut __IloOut<'_>, xs: &[i64]) -> f64 {
    out.buf.reserve(xs.len() * 4);
    for &n in xs {
        out.buf
            .extend_from_slice(&(n.clamp(0, u32::MAX as i64) as u32).to_le_bytes());
    }
    out.maybe_flush();
    (xs.len() * 4) as f64
}

#[inline(always)]
fn __ilo_at<T: Clone>(xs: &[T], idx_f: f64) -> T {
    let mut i = idx_f.floor() as i64;
    if i < 0 {
        i += xs.len() as i64;
    }
    if i < 0 || (i as usize) >= xs.len() {
        eprintln!("runtime error[ILO-R009]: index {} out of bounds (len {})", idx_f, xs.len());
        std::process::exit(1);
    }
    xs[i as usize].clone()
}

#[inline(always)]
fn __ilo_hd<T: Clone>(xs: &[T]) -> T {
    if xs.is_empty() {
        eprintln!("runtime error[ILO-R009]: hd: empty list");
        std::process::exit(1);
    }
    xs[0].clone()
}

#[inline(always)]
fn __ilo_tl<T: Clone>(xs: &[T]) -> Vec<T> {
    if xs.is_empty() {
        eprintln!("runtime error[ILO-R009]: tl: empty list");
        std::process::exit(1);
    }
    xs[1..].to_vec()
}

#[inline(always)]
fn __ilo_avg_f64(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        eprintln!("runtime error[ILO-R009]: avg: empty list");
        std::process::exit(1);
    }
    xs.iter().copied().sum::<f64>() / (xs.len() as f64)
}

#[inline(always)]
fn __ilo_avg_i64(xs: &[i64]) -> f64 {
    if xs.is_empty() {
        eprintln!("runtime error[ILO-R009]: avg: empty list");
        std::process::exit(1);
    }
    (xs.iter().copied().sum::<i64>() as f64) / (xs.len() as f64)
}

#[inline(always)]
fn __ilo_lst<T: Clone>(xs: &[T], idx_f: f64, val: T) -> Vec<T> {
    if !idx_f.is_finite() || idx_f < 0.0 || idx_f.fract() != 0.0 || idx_f >= (xs.len() as f64) {
        eprintln!("runtime error[ILO-R009]: lst index {} out of bounds (len {})", idx_f, xs.len());
        std::process::exit(1);
    }
    let mut out = xs.to_vec();
    out[idx_f as usize] = val;
    out
}

#[inline(always)]
fn __ilo_resolve_slice_count(n: f64, len: usize, op: &str) -> usize {
    if !n.is_finite() || n.fract() != 0.0 {
        eprintln!("runtime error[ILO-R009]: {}: count must be an integer", op);
        std::process::exit(1);
    }
    let ni = n as i64;
    if ni >= 0 {
        (ni as usize).min(len)
    } else {
        (len as i64).saturating_add(ni).max(0) as usize
    }
}

#[inline(always)]
fn __ilo_take<T: Clone>(n: f64, xs: &[T]) -> Vec<T> {
    let end = __ilo_resolve_slice_count(n, xs.len(), "take");
    xs[..end].to_vec()
}

#[inline(always)]
fn __ilo_take_str(n: f64, s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let end = __ilo_resolve_slice_count(n, chars.len(), "take");
    chars[..end].iter().collect()
}

#[inline(always)]
fn __ilo_drop<T: Clone>(n: f64, xs: &[T]) -> Vec<T> {
    let start = __ilo_resolve_slice_count(n, xs.len(), "drop");
    xs[start..].to_vec()
}

#[inline(always)]
fn __ilo_drop_str(n: f64, s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let start = __ilo_resolve_slice_count(n, chars.len(), "drop");
    chars[start..].iter().collect()
}

#[inline(always)]
fn __ilo_resolve_slc_bound(raw: i64, len: usize) -> usize {
    if raw < 0 {
        ((len as i64) + raw).max(0) as usize
    } else {
        (raw as usize).min(len)
    }
}

#[inline(always)]
fn __ilo_slc_bounds(start_f: f64, end_f: f64, len: usize) -> (usize, usize) {
    if !start_f.is_finite() || start_f.fract() != 0.0 || !end_f.is_finite() || end_f.fract() != 0.0 {
        eprintln!("runtime error[ILO-R009]: slc indices must be integers");
        std::process::exit(1);
    }
    let start_raw = start_f as i64;
    let end_raw = end_f as i64;
    let start = __ilo_resolve_slc_bound(start_raw, len);
    let end = if start_raw >= 0 && end_raw == -1 {
        len
    } else {
        __ilo_resolve_slc_bound(end_raw, len)
    };
    if start >= end { (0, 0) } else { (start, end) }
}

#[inline(always)]
fn __ilo_slc_list<T: Clone>(xs: &[T], start_f: f64, end_f: f64) -> Vec<T> {
    let (s, e) = __ilo_slc_bounds(start_f, end_f, xs.len());
    xs[s..e].to_vec()
}

#[inline(always)]
fn __ilo_slc_str(s: &str, start_f: f64, end_f: f64) -> String {
    let chars: Vec<char> = s.chars().collect();
    let (st, en) = __ilo_slc_bounds(start_f, end_f, chars.len());
    chars[st..en].iter().collect()
}

#[inline(always)]
fn __ilo_fmt2(val: f64, digits_f: f64) -> String {
    let digits = if !digits_f.is_finite() || digits_f <= 0.0 {
        0usize
    } else {
        (digits_f as usize).min(20)
    };
    format!("{:.*}", digits, val)
}

enum __IloFmtArg {
    Num(f64),
    Text(String),
}

impl __IloFmtArg {
    fn as_text(&self) -> String {
        match self {
            __IloFmtArg::Num(n) => n.ilo_fmt(),
            __IloFmtArg::Text(s) => s.clone(),
        }
    }
}

fn __ilo_fmt(template: &str, args: &[__IloFmtArg]) -> String {
    const MAX_FMT_WIDTH: usize = 10_000;
    const MAX_FMT_PREC: usize = 10_000;
    let is_plain_width = |s: &str| {
        !s.is_empty()
            && s.chars().all(|c| c.is_ascii_digit())
            && !(s.len() > 1 && s.starts_with('0'))
    };
    let mut result = String::with_capacity(template.len());
    let mut arg_idx = 0usize;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' && matches!(chars.peek(), Some('}') | Some(':') | Some('.')) {
            let mut spec = String::from("{");
            let mut terminated = false;
            for sc in chars.by_ref() {
                spec.push(sc);
                if sc == '}' {
                    terminated = true;
                    break;
                }
            }
            if !terminated {
                result.push_str(&spec);
                continue;
            }
            if spec == "{}" {
                if arg_idx < args.len() {
                    result.push_str(&args[arg_idx].as_text());
                    arg_idx += 1;
                } else {
                    result.push_str("{}");
                }
                continue;
            }
            let inner = &spec[1..spec.len() - 1];
            let parsed_prec = if let Some(digits) =
                inner.strip_prefix('.').and_then(|s| s.strip_suffix('f'))
                && !digits.is_empty()
                && digits.chars().all(|ch| ch.is_ascii_digit())
            {
                digits.parse::<usize>().ok()
            } else if let Some(body) = inner.strip_prefix(':')
                && let Some(digits) = body.strip_prefix('.').and_then(|s| s.strip_suffix('f'))
                && !digits.is_empty()
                && digits.chars().all(|ch| ch.is_ascii_digit())
            {
                digits.parse::<usize>().ok()
            } else {
                None
            };
            if let Some(prec) = parsed_prec {
                if prec > MAX_FMT_PREC {
                    eprintln!("runtime error[ILO-R009]: fmt spec `{spec}` precision exceeds maximum {MAX_FMT_PREC}");
                    std::process::exit(1);
                }
                if arg_idx >= args.len() {
                    eprintln!("runtime error[ILO-R009]: fmt template spec `{spec}` has no matching value arg");
                    std::process::exit(1);
                }
                let arg = &args[arg_idx];
                arg_idx += 1;
                match arg {
                    __IloFmtArg::Num(v) => result.push_str(&format!("{:.*}", prec, v)),
                    __IloFmtArg::Text(t) => {
                        eprintln!("runtime error[ILO-R009]: fmt spec `{spec}`: decimal-precision spec requires a number, got {t:?}");
                        std::process::exit(1);
                    }
                }
                continue;
            }
            let Some(body) = inner.strip_prefix(':') else {
                eprintln!("runtime error[ILO-R009]: fmt: unsupported placeholder spec `{spec}`");
                std::process::exit(1);
            };
            if let Some(w_s) = body.strip_prefix('<')
                && is_plain_width(w_s)
                && let Ok(w) = w_s.parse::<usize>()
            {
                if w > MAX_FMT_WIDTH {
                    eprintln!("runtime error[ILO-R009]: fmt spec `{spec}` width exceeds maximum {MAX_FMT_WIDTH}");
                    std::process::exit(1);
                }
                if arg_idx >= args.len() {
                    eprintln!("runtime error[ILO-R009]: fmt template spec `{spec}` has no matching value arg");
                    std::process::exit(1);
                }
                let s = args[arg_idx].as_text();
                arg_idx += 1;
                let len = s.chars().count();
                result.push_str(&s);
                for _ in len..w {
                    result.push(' ');
                }
            } else if let Some(w_s) = body.strip_suffix('d')
                && is_plain_width(w_s)
                && let Ok(w) = w_s.parse::<usize>()
            {
                if w > MAX_FMT_WIDTH {
                    eprintln!("runtime error[ILO-R009]: fmt spec `{spec}` width exceeds maximum {MAX_FMT_WIDTH}");
                    std::process::exit(1);
                }
                if arg_idx >= args.len() {
                    eprintln!("runtime error[ILO-R009]: fmt template spec `{spec}` has no matching value arg");
                    std::process::exit(1);
                }
                let arg = &args[arg_idx];
                arg_idx += 1;
                let s = match arg {
                    __IloFmtArg::Num(n) => format!("{}", *n as i64),
                    __IloFmtArg::Text(t) => {
                        eprintln!("runtime error[ILO-R009]: fmt spec `{spec}`: `d` width spec requires a number, got {t:?}");
                        std::process::exit(1);
                    }
                };
                let len = s.chars().count();
                for _ in len..w {
                    result.push(' ');
                }
                result.push_str(&s);
            } else if is_plain_width(body)
                && let Ok(w) = body.parse::<usize>()
            {
                if w > MAX_FMT_WIDTH {
                    eprintln!("runtime error[ILO-R009]: fmt spec `{spec}` width exceeds maximum {MAX_FMT_WIDTH}");
                    std::process::exit(1);
                }
                if arg_idx >= args.len() {
                    eprintln!("runtime error[ILO-R009]: fmt template spec `{spec}` has no matching value arg");
                    std::process::exit(1);
                }
                let s = args[arg_idx].as_text();
                arg_idx += 1;
                let len = s.chars().count();
                for _ in len..w {
                    result.push(' ');
                }
                result.push_str(&s);
            } else {
                eprintln!("runtime error[ILO-R009]: fmt: unsupported placeholder spec `{spec}`");
                std::process::exit(1);
            }
        } else {
            result.push(c);
        }
    }
    result
}

#[inline(always)]
fn __ilo_range(a: f64, b: f64) -> Vec<f64> {
    if !a.is_finite() || !b.is_finite() || a.fract() != 0.0 || b.fract() != 0.0 {
        eprintln!("runtime error[ILO-R009]: range requires integer bounds, got {}..{}", a, b);
        std::process::exit(1);
    }
    let start = a as i64;
    let end = b as i64;
    if start >= end {
        return Vec::new();
    }
    let count = (end as i128) - (start as i128);
    if count > 1_000_000 {
        eprintln!("runtime error[ILO-R009]: range size {} exceeds limit 1000000", count);
        std::process::exit(1);
    }
    (start..end).map(|i| i as f64).collect()
}

#[inline(always)]
fn __ilo_unq<T: Clone + PartialEq>(xs: &[T]) -> Vec<T> {
    let mut out = Vec::with_capacity(xs.len());
    for item in xs {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// Enforce optional runtime filesystem capability policy (`ILO_SANDBOX`,
/// `ILO_ALLOW_READ`, `ILO_ALLOW_WRITE`) for transpiled `/fs` builtins.
/// Returns `(resolved_path, sandbox_active)`.
fn __ilo_check_fs_cap(path: &str, write: bool) -> Result<(std::path::PathBuf, bool), String> {
    let sandbox = std::env::var("ILO_SANDBOX")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0");
    let any_allow_set = std::env::var_os("ILO_ALLOW_READ").is_some()
        || std::env::var_os("ILO_ALLOW_WRITE").is_some();
    if !sandbox && !any_allow_set {
        return Ok((std::path::PathBuf::from(path), false));
    }
    let allow_var = if write { "ILO_ALLOW_WRITE" } else { "ILO_ALLOW_READ" };
    let allow_raw = std::env::var(allow_var).ok();
    let prefixes: Vec<std::path::PathBuf> = allow_raw
        .unwrap_or_default()
        .split([':', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::fs::canonicalize(s).ok())
        .collect();
    if prefixes.is_empty() {
        return Err(format!(
            "capability denied: {} access to '{}' blocked in sandbox mode",
            if write { "write" } else { "read" },
            path
        ));
    }
    let target = std::path::Path::new(path);
    let resolved = match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                std::fs::canonicalize(target).map_err(|e| {
                    format!("capability denied: symlink '{}' cannot be resolved: {e}", path)
                })?
            } else {
                std::fs::canonicalize(target).map_err(|e| format!("capability denied: {e}"))?
            }
        }
        Err(_) if write => {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            let canon_parent =
                std::fs::canonicalize(parent).map_err(|e| format!("capability denied: {e}"))?;
            let fname = target
                .file_name()
                .ok_or_else(|| "capability denied: invalid write path".to_string())?;
            canon_parent.join(fname)
        }
        Err(_) => {
            return Err(format!("capability denied: cannot resolve '{}'", path));
        }
    };
    if prefixes.iter().any(|p| resolved.starts_with(p)) {
        Ok((resolved, true))
    } else {
        Err(format!(
            "capability denied: {} access to '{}' outside allowed paths",
            if write { "write" } else { "read" },
            path
        ))
    }
}

#[cfg(unix)]
fn __ilo_open_nofollow(opts: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt as _;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    const O_NOFOLLOW: i32 = 0x0100;
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    const O_NOFOLLOW: i32 = 0x10000;
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    const O_NOFOLLOW: i32 = 0x20000;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "linux"
    )))]
    const O_NOFOLLOW: i32 = 0;
    if O_NOFOLLOW != 0 {
        opts.custom_flags(O_NOFOLLOW);
    }
}

fn __ilo_rd(path: &str) -> Result<String, String> {
    use std::io::Read as _;
    let (resolved, sandboxed) = __ilo_check_fs_cap(path, false)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    if sandboxed {
        __ilo_open_nofollow(&mut opts);
    }
    let mut f = opts.open(&resolved).map_err(|e| e.to_string())?;
    let mut s = String::new();
    f.read_to_string(&mut s).map_err(|e| e.to_string())?;
    Ok(s)
}

fn __ilo_wr(path: String, content: &str) -> Result<String, String> {
    let (resolved, sandboxed) = __ilo_check_fs_cap(&path, true)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if sandboxed {
        __ilo_open_nofollow(&mut opts);
    }
    let mut f = opts.open(&resolved).map_err(|e| e.to_string())?;
    f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

fn __ilo_check_stdin_cap() -> Result<(), String> {
    let sandbox = std::env::var("ILO_SANDBOX")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0");
    let any_allow_set = std::env::var_os("ILO_ALLOW_READ").is_some()
        || std::env::var_os("ILO_ALLOW_WRITE").is_some();
    if sandbox || any_allow_set {
        return Err("capability denied: io access to 'stdin' blocked in sandbox mode".to_string());
    }
    Ok(())
}

fn __ilo_rdin() -> Result<String, String> {
    use std::io::Read as _;
    __ilo_check_stdin_cap()?;
    let mut s = String::new();
    std::io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| e.to_string())?;
    Ok(s)
}

fn __ilo_rdinl() -> Result<Vec<String>, String> {
    use std::io::BufRead as _;
    __ilo_check_stdin_cap()?;
    let stdin = std::io::stdin();
    let mut lines = Vec::new();
    for line in stdin.lock().lines() {
        lines.push(line.map_err(|e| e.to_string())?);
    }
    Ok(lines)
}

"#,
    );
}

fn emit_entry_main(
    out: &mut String,
    entry: &str,
    sig: &FnSig,
    body: &[Spanned<Stmt>],
) -> Result<(), BackendError> {
    let suppress = should_suppress_auto_echo(body);
    out.push_str("fn main() {\n");
    out.push_str("    let __stdout = std::io::stdout();\n");
    out.push_str("    let mut __ilo_out = __IloOut::new(__stdout.lock());\n");

    let mut call_args: Vec<String> = Vec::new();
    if sig.uses_io {
        call_args.push("&mut __ilo_out".to_string());
    }
    if !sig.params.is_empty() {
        out.push_str("    let __cli_args: Vec<String> = std::env::args().skip(1).collect();\n");
        for (idx, (pname, pty)) in sig.params.iter().enumerate() {
            let arg_var = format!("__arg_{idx}");
            match pty {
                RustTy::Num => {
                    let _ = writeln!(
                        out,
                        "    let {arg_var}: f64 = __cli_args.get({idx}).and_then(|s| s.parse::<f64>().ok()).unwrap_or_else(|| {{ eprintln!(\"error: expected number argument for '{pname}'\"); std::process::exit(1); }});"
                    );
                }
                RustTy::Int => {
                    let _ = writeln!(
                        out,
                        "    let {arg_var}: i64 = __cli_args.get({idx}).and_then(|s| s.parse::<i64>().ok()).unwrap_or_else(|| {{ eprintln!(\"error: expected integer argument for '{pname}'\"); std::process::exit(1); }});"
                    );
                }
                RustTy::Bool => {
                    let _ = writeln!(
                        out,
                        "    let {arg_var}: bool = __cli_args.get({idx}).map(|s| s == \"true\" || s == \"1\").unwrap_or_else(|| {{ eprintln!(\"error: expected bool argument for '{pname}'\"); std::process::exit(1); }});"
                    );
                }
                RustTy::Text => {
                    let _ = writeln!(
                        out,
                        "    let {arg_var}: String = __cli_args.get({idx}).cloned().unwrap_or_else(|| {{ eprintln!(\"error: expected text argument for '{pname}'\"); std::process::exit(1); }});"
                    );
                }
                _ => {
                    return Err(unsupported(format!("entry_param:{pname}:{pty:?}")));
                }
            }
            call_args.push(arg_var);
        }
    }

    let _ = writeln!(
        out,
        "    let __res = {}({});",
        fn_ident(entry),
        call_args.join(", ")
    );
    if matches!(sig.ret, RustTy::Result(_, _)) {
        out.push_str("    match __res {\n");
        out.push_str("        Ok(__v) => {\n");
        if !suppress {
            out.push_str(
                "            let _ = writeln!(&mut __ilo_out.buf, \"{}\", __v.ilo_fmt());\n",
            );
        }
        out.push_str("            __ilo_out.flush();\n");
        out.push_str("        }\n");
        out.push_str("        Err(__e) => {\n");
        out.push_str("            __ilo_out.flush();\n");
        out.push_str("            eprintln!(\"^{}\", __e.ilo_fmt());\n");
        out.push_str("            std::process::exit(1);\n");
        out.push_str("        }\n");
        out.push_str("    }\n");
    } else {
        if !suppress {
            out.push_str("    let _ = writeln!(&mut __ilo_out.buf, \"{}\", __res.ilo_fmt());\n");
        }
        out.push_str("    __ilo_out.flush();\n");
    }
    out.push_str("}\n");
    Ok(())
}

fn should_suppress_auto_echo(body: &[Spanned<Stmt>]) -> bool {
    let Some(last) = body.last() else {
        return false;
    };
    if let Stmt::Expr(Expr::Call { function, args, .. }) = &last.node
        && (function == "prnt" || function == "prnt-u32-le")
        && !matches!(args.first(), Some(Expr::Ok(_) | Expr::Err(_)))
    {
        return true;
    }
    let ends_with_loop = matches!(
        last.node,
        Stmt::ForEach { .. } | Stmt::ForRange { .. } | Stmt::While { .. }
    );
    if !ends_with_loop {
        return false;
    }
    !body_has_early_return(body)
}

fn body_has_early_return(body: &[Spanned<Stmt>]) -> bool {
    body.iter().any(|s| stmt_has_early_return(&s.node))
}

fn stmt_has_early_return(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return(_) => true,
        Stmt::Guard {
            braceless,
            body,
            else_body,
            ..
        } => {
            *braceless
                || body_has_early_return(body)
                || else_body
                    .as_ref()
                    .is_some_and(|eb| body_has_early_return(eb))
        }
        Stmt::ForEach { body, .. } | Stmt::ForRange { body, .. } | Stmt::While { body, .. } => {
            body_has_early_return(body)
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| body_has_early_return(&a.body)),
        _ => false,
    }
}

fn body_has_return(body: &[Spanned<Stmt>]) -> bool {
    body.iter().any(|s| stmt_has_return(&s.node))
}

fn stmt_has_return(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return(_) => true,
        Stmt::Guard {
            body, else_body, ..
        } => body_has_return(body) || else_body.as_ref().is_some_and(|eb| body_has_return(eb)),
        Stmt::ForEach { body, .. } | Stmt::ForRange { body, .. } | Stmt::While { body, .. } => {
            body_has_return(body)
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| body_has_return(&a.body)),
        _ => false,
    }
}

fn body_calls_io_builtin(body: &[Spanned<Stmt>]) -> bool {
    let io_set: HashSet<String> = ["prnt", "prnt-u32-le"]
        .into_iter()
        .map(String::from)
        .collect();
    body_calls_any(body, &io_set)
}

fn body_calls_any(body: &[Spanned<Stmt>], targets: &HashSet<String>) -> bool {
    body.iter().any(|s| stmt_calls_any(&s.node, targets))
}

fn stmt_calls_any(stmt: &Stmt, targets: &HashSet<String>) -> bool {
    match stmt {
        Stmt::Let { value, .. } => expr_calls_any(value, targets),
        Stmt::Guard {
            condition,
            body,
            else_body,
            ..
        } => {
            expr_calls_any(condition, targets)
                || body_calls_any(body, targets)
                || else_body
                    .as_ref()
                    .is_some_and(|eb| body_calls_any(eb, targets))
        }
        Stmt::ForEach {
            collection, body, ..
        } => expr_calls_any(collection, targets) || body_calls_any(body, targets),
        Stmt::ForRange {
            start,
            end,
            step,
            body,
            ..
        } => {
            expr_calls_any(start, targets)
                || expr_calls_any(end, targets)
                || step.as_ref().is_some_and(|e| expr_calls_any(e, targets))
                || body_calls_any(body, targets)
        }
        Stmt::While { condition, body } => {
            expr_calls_any(condition, targets) || body_calls_any(body, targets)
        }
        Stmt::Return(e) | Stmt::Expr(e) => expr_calls_any(e, targets),
        Stmt::Break(opt) => opt.as_ref().is_some_and(|e| expr_calls_any(e, targets)),
        Stmt::Continue => false,
        Stmt::Match { subject, arms } => {
            subject.as_ref().is_some_and(|e| expr_calls_any(e, targets))
                || arms.iter().any(|a| body_calls_any(&a.body, targets))
        }
        Stmt::Destructure { value, .. } => expr_calls_any(value, targets),
        Stmt::Defer { expr, .. } => expr_calls_any(expr, targets),
    }
}

fn expr_calls_any(expr: &Expr, targets: &HashSet<String>) -> bool {
    match expr {
        Expr::Call { function, args, .. } => {
            targets.contains(function) || args.iter().any(|a| expr_calls_any(a, targets))
        }
        Expr::BinOp { left, right, .. } => {
            expr_calls_any(left, targets) || expr_calls_any(right, targets)
        }
        Expr::UnaryOp { operand, .. } => expr_calls_any(operand, targets),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_calls_any(condition, targets)
                || expr_calls_any(then_expr, targets)
                || expr_calls_any(else_expr, targets)
        }
        Expr::List(items) => items.iter().any(|i| expr_calls_any(i, targets)),
        Expr::Index { object, .. } | Expr::Field { object, .. } => expr_calls_any(object, targets),
        Expr::Ok(e) | Expr::Err(e) | Expr::Todo(e) | Expr::Panic(e) => expr_calls_any(e, targets),
        Expr::Literal(_) => false,
        Expr::Ref(name) => targets.contains(name),
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, e)| expr_calls_any(e, targets))
        }
        Expr::With { object, updates } => {
            expr_calls_any(object, targets)
                || updates.iter().any(|(_, e)| expr_calls_any(e, targets))
        }
        Expr::NilCoalesce { value, default } => {
            expr_calls_any(value, targets) || expr_calls_any(default, targets)
        }
        Expr::Match { subject, arms } => {
            subject.as_ref().is_some_and(|e| expr_calls_any(e, targets))
                || arms.iter().any(|a| body_calls_any(&a.body, targets))
        }
        Expr::MakeClosure { fn_name, captures } => {
            targets.contains(fn_name) || captures.iter().any(|e| expr_calls_any(e, targets))
        }
    }
}

fn stmts_ref_var(stmts: &[Spanned<Stmt>], name: &str) -> bool {
    stmts.iter().any(|s| stmt_refs_var(&s.node, name))
}

fn stmt_refs_var(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Let { name: lhs, value } => lhs == name || expr_refs_var(value, name),
        Stmt::Guard {
            condition,
            body,
            else_body,
            ..
        } => {
            expr_refs_var(condition, name)
                || stmts_ref_var(body, name)
                || else_body.as_ref().is_some_and(|eb| stmts_ref_var(eb, name))
        }
        Stmt::ForEach {
            collection, body, ..
        } => expr_refs_var(collection, name) || stmts_ref_var(body, name),
        Stmt::ForRange {
            start,
            end,
            step,
            body,
            ..
        } => {
            expr_refs_var(start, name)
                || expr_refs_var(end, name)
                || step.as_ref().is_some_and(|e| expr_refs_var(e, name))
                || stmts_ref_var(body, name)
        }
        Stmt::While { condition, body } => {
            expr_refs_var(condition, name) || stmts_ref_var(body, name)
        }
        Stmt::Return(e) | Stmt::Expr(e) | Stmt::Destructure { value: e, .. } => {
            expr_refs_var(e, name)
        }
        Stmt::Break(opt) => opt.as_ref().is_some_and(|e| expr_refs_var(e, name)),
        Stmt::Continue => false,
        Stmt::Match { subject, arms } => {
            subject.as_ref().is_some_and(|e| expr_refs_var(e, name))
                || arms.iter().any(|a| stmts_ref_var(&a.body, name))
        }
        Stmt::Defer { expr, .. } => expr_refs_var(expr, name),
    }
}

fn expr_refs_var(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Ref(n) => n == name,
        Expr::Call { args, .. } | Expr::List(args) => args.iter().any(|a| expr_refs_var(a, name)),
        Expr::BinOp { left, right, .. } => expr_refs_var(left, name) || expr_refs_var(right, name),
        Expr::UnaryOp { operand, .. }
        | Expr::Index {
            object: operand, ..
        }
        | Expr::Field {
            object: operand, ..
        }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand) => expr_refs_var(operand, name),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_refs_var(condition, name)
                || expr_refs_var(then_expr, name)
                || expr_refs_var(else_expr, name)
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, e)| expr_refs_var(e, name))
        }
        Expr::With { object, updates } => {
            expr_refs_var(object, name) || updates.iter().any(|(_, e)| expr_refs_var(e, name))
        }
        Expr::NilCoalesce { value, default } => {
            expr_refs_var(value, name) || expr_refs_var(default, name)
        }
        Expr::Match { subject, arms } => {
            subject.as_ref().is_some_and(|e| expr_refs_var(e, name))
                || arms.iter().any(|a| stmts_ref_var(&a.body, name))
        }
        Expr::MakeClosure { captures, .. } => captures.iter().any(|e| expr_refs_var(e, name)),
        Expr::Literal(_) => false,
    }
}

fn stmts_reassign_var(stmts: &[Spanned<Stmt>], name: &str) -> bool {
    for s in stmts {
        match &s.node {
            Stmt::Let { name: lhs, .. } if lhs == name => return true,
            Stmt::Guard {
                body, else_body, ..
            } => {
                if stmts_reassign_var(body, name)
                    || else_body
                        .as_ref()
                        .is_some_and(|eb| stmts_reassign_var(eb, name))
                {
                    return true;
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } | Stmt::While { body, .. } => {
                if stmts_reassign_var(body, name) {
                    return true;
                }
            }
            Stmt::Match { arms, .. } if arms.iter().any(|a| stmts_reassign_var(&a.body, name)) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn collect_map_var_hints<'a>(
    stmts: &'a [Spanned<Stmt>],
    names: &mut HashSet<String>,
    local_lets: &mut Vec<(&'a str, &'a Expr)>,
    msets: &mut Vec<(&'a Expr, &'a Expr)>,
    mgets: &mut Vec<(&'a Expr, Option<&'a Expr>)>,
    fn_calls: &mut Vec<(&'a str, usize)>,
    returned: &mut bool,
    is_tail: bool,
) {
    let last_idx = stmts.len().saturating_sub(1);
    for (idx, s) in stmts.iter().enumerate() {
        let stmt_tail = is_tail && idx == last_idx;
        match &s.node {
            Stmt::Let { name: lhs, value } => {
                if let Expr::Ref(r) = value
                    && names.contains(r)
                {
                    names.insert(lhs.clone());
                } else {
                    local_lets.push((lhs.as_str(), value));
                }
                collect_map_expr_hints(value, names, local_lets, msets, mgets, fn_calls);
                if stmt_tail && names.contains(lhs) {
                    *returned = true;
                }
            }
            Stmt::Return(e) => {
                if let Expr::Ref(r) = e
                    && names.contains(r)
                {
                    *returned = true;
                }
                collect_map_expr_hints(e, names, local_lets, msets, mgets, fn_calls);
            }
            Stmt::Expr(e) => {
                if stmt_tail
                    && let Expr::Ref(r) = e
                    && names.contains(r)
                {
                    *returned = true;
                }
                collect_map_expr_hints(e, names, local_lets, msets, mgets, fn_calls);
            }
            Stmt::Destructure { value, .. } => {
                collect_map_expr_hints(value, names, local_lets, msets, mgets, fn_calls);
            }
            Stmt::Guard {
                condition,
                body,
                else_body,
                braceless,
                ..
            } => {
                collect_map_expr_hints(condition, names, local_lets, msets, mgets, fn_calls);
                let inner_tail = *braceless || stmt_tail;
                collect_map_var_hints(
                    body, names, local_lets, msets, mgets, fn_calls, returned, inner_tail,
                );
                if let Some(eb) = else_body {
                    collect_map_var_hints(
                        eb, names, local_lets, msets, mgets, fn_calls, returned, stmt_tail,
                    );
                }
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_map_expr_hints(start, names, local_lets, msets, mgets, fn_calls);
                collect_map_expr_hints(end, names, local_lets, msets, mgets, fn_calls);
                if let Some(st) = step {
                    collect_map_expr_hints(st, names, local_lets, msets, mgets, fn_calls);
                }
                collect_map_var_hints(
                    body, names, local_lets, msets, mgets, fn_calls, returned, stmt_tail,
                );
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                collect_map_expr_hints(collection, names, local_lets, msets, mgets, fn_calls);
                collect_map_var_hints(
                    body, names, local_lets, msets, mgets, fn_calls, returned, stmt_tail,
                );
            }
            Stmt::While { condition, body } => {
                collect_map_expr_hints(condition, names, local_lets, msets, mgets, fn_calls);
                collect_map_var_hints(
                    body, names, local_lets, msets, mgets, fn_calls, returned, stmt_tail,
                );
            }
            Stmt::Match { subject, arms } => {
                if let Some(sub) = subject {
                    collect_map_expr_hints(sub, names, local_lets, msets, mgets, fn_calls);
                }
                for a in arms {
                    collect_map_var_hints(
                        &a.body, names, local_lets, msets, mgets, fn_calls, returned, stmt_tail,
                    );
                }
            }
            Stmt::Break(opt) => {
                if let Some(e) = opt {
                    collect_map_expr_hints(e, names, local_lets, msets, mgets, fn_calls);
                }
            }
            Stmt::Defer { expr, .. } => {
                collect_map_expr_hints(expr, names, local_lets, msets, mgets, fn_calls);
            }
            Stmt::Continue => {}
        }
    }
}

fn collect_map_expr_hints<'a>(
    expr: &'a Expr,
    names: &HashSet<String>,
    local_lets: &mut Vec<(&'a str, &'a Expr)>,
    msets: &mut Vec<(&'a Expr, &'a Expr)>,
    mgets: &mut Vec<(&'a Expr, Option<&'a Expr>)>,
    fn_calls: &mut Vec<(&'a str, usize)>,
) {
    match expr {
        Expr::NilCoalesce { value, default } => {
            if let Expr::Call { function, args, .. } = value.as_ref()
                && function == "mget"
                && args.len() == 2
                && matches!(&args[0], Expr::Ref(r) if names.contains(r))
            {
                mgets.push((&args[1], Some(default.as_ref())));
            }
            collect_map_expr_hints(value, names, local_lets, msets, mgets, fn_calls);
            collect_map_expr_hints(default, names, local_lets, msets, mgets, fn_calls);
        }
        Expr::Call { function, args, .. } => {
            if function == "mset"
                && args.len() == 3
                && matches!(&args[0], Expr::Ref(r) if names.contains(r))
            {
                msets.push((&args[1], &args[2]));
            } else if function == "mget-or"
                && args.len() == 3
                && matches!(&args[0], Expr::Ref(r) if names.contains(r))
            {
                mgets.push((&args[1], Some(&args[2])));
            } else if function == "mget"
                && args.len() == 2
                && matches!(&args[0], Expr::Ref(r) if names.contains(r))
            {
                mgets.push((&args[1], None));
            } else {
                for (i, a) in args.iter().enumerate() {
                    if let Expr::Ref(r) = a
                        && names.contains(r)
                    {
                        fn_calls.push((function.as_str(), i));
                    }
                }
            }
            for a in args {
                collect_map_expr_hints(a, names, local_lets, msets, mgets, fn_calls);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_map_expr_hints(left, names, local_lets, msets, mgets, fn_calls);
            collect_map_expr_hints(right, names, local_lets, msets, mgets, fn_calls);
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Index {
            object: operand, ..
        }
        | Expr::Field {
            object: operand, ..
        }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand) => {
            collect_map_expr_hints(operand, names, local_lets, msets, mgets, fn_calls)
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_map_expr_hints(condition, names, local_lets, msets, mgets, fn_calls);
            collect_map_expr_hints(then_expr, names, local_lets, msets, mgets, fn_calls);
            collect_map_expr_hints(else_expr, names, local_lets, msets, mgets, fn_calls);
        }
        Expr::List(items)
        | Expr::MakeClosure {
            captures: items, ..
        } => {
            for a in items {
                collect_map_expr_hints(a, names, local_lets, msets, mgets, fn_calls);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, e) in fields {
                collect_map_expr_hints(e, names, local_lets, msets, mgets, fn_calls);
            }
        }
        Expr::With { object, updates } => {
            collect_map_expr_hints(object, names, local_lets, msets, mgets, fn_calls);
            for (_, e) in updates {
                collect_map_expr_hints(e, names, local_lets, msets, mgets, fn_calls);
            }
        }
        Expr::Match { subject, arms } => {
            if let Some(sub) = subject {
                collect_map_expr_hints(sub, names, local_lets, msets, mgets, fn_calls);
            }
            let mut dummy_names = names.clone();
            let mut dummy_ret = false;
            for a in arms {
                collect_map_var_hints(
                    &a.body,
                    &mut dummy_names,
                    local_lets,
                    msets,
                    mgets,
                    fn_calls,
                    &mut dummy_ret,
                    false,
                );
            }
        }
        Expr::Ref(_) | Expr::Literal(_) => {}
    }
}

fn is_pure_bound_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(Literal::Number(_)) | Expr::Ref(_) => true,
        Expr::UnaryOp {
            op: UnaryOp::Negate,
            operand,
        } => is_pure_bound_expr(operand),
        Expr::BinOp {
            op: BinOp::Add | BinOp::Subtract | BinOp::Multiply,
            left,
            right,
        } => is_pure_bound_expr(left) && is_pure_bound_expr(right),
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum TailMode<'s> {
    Discard,
    Return,
    Assign(&'s str),
}

impl TailMode<'_> {
    fn is_discard(self) -> bool {
        matches!(self, TailMode::Discard)
    }
}

fn ty_matches_ret(val_ty: &RustTy, ret_ty: &RustTy) -> bool {
    val_ty == ret_ty
        || matches!(
            (val_ty, ret_ty),
            (RustTy::Int, RustTy::Num)
                | (RustTy::ListUnknown, RustTy::List(_))
                | (RustTy::NilUnknown, RustTy::Optional(_))
                | (RustTy::MapUnknown, RustTy::Map(_, _))
        )
        || matches!((val_ty, ret_ty), (RustTy::List(a), RustTy::List(b)) if (**a == RustTy::Int && **b == RustTy::Num) || (**a == RustTy::NilUnknown && matches!(**b, RustTy::Optional(_))))
        || matches!((val_ty, ret_ty), (RustTy::Optional(a), RustTy::Optional(b)) if **a == RustTy::Int && **b == RustTy::Num)
        || matches!(ret_ty, RustTy::Optional(inner) if **inner == *val_ty || (val_ty == &RustTy::Int && **inner == RustTy::Num))
}

fn coerce_expr(code: String, from: &RustTy, to: &RustTy) -> Result<String, BackendError> {
    if from == to {
        return Ok(code);
    }
    match (from, to) {
        (RustTy::Int, RustTy::Num) => Ok(format!("(({code}) as f64)")),
        (RustTy::List(a), RustTy::List(b)) if **a == RustTy::Int && **b == RustTy::Num => Ok(
            format!("({code}).into_iter().map(|__x| __x as f64).collect::<Vec<f64>>()"),
        ),
        (RustTy::List(a), RustTy::List(b))
            if **a == RustTy::NilUnknown && matches!(**b, RustTy::Optional(_)) =>
        {
            Ok(format!(
                "({code}).into_iter().map(|_| None).collect::<Vec<{}>>()",
                b.rust_type_str()?
            ))
        }
        (RustTy::Optional(a), RustTy::Optional(b)) if **a == RustTy::Int && **b == RustTy::Num => {
            Ok(format!("({code}).map(|__x| __x as f64)"))
        }
        (RustTy::NilUnknown, RustTy::Optional(_)) => {
            if code == "None" || code == "Option::<f64>::None" {
                Ok("None".to_string())
            } else {
                Ok(format!("{{ let _ = ({code}); None }}"))
            }
        }
        (RustTy::ListUnknown, RustTy::List(inner)) => {
            if code == "Vec::new()" {
                Ok(format!("Vec::<{}>::new()", inner.rust_type_str()?))
            } else {
                Ok(code)
            }
        }
        (RustTy::MapUnknown, RustTy::Map(k, v)) => {
            if code == "std::collections::BTreeMap::new()" {
                Ok(format!(
                    "std::collections::BTreeMap::<{}, {}>::new()",
                    k.rust_type_str()?,
                    v.rust_type_str()?
                ))
            } else {
                Ok(code)
            }
        }
        (inner_ty, RustTy::Optional(opt_inner)) if !matches!(inner_ty, RustTy::Optional(_)) => {
            let inner = coerce_expr(code, inner_ty, opt_inner)?;
            Ok(format!("Some({inner})"))
        }
        _ => Ok(code),
    }
}

struct FnEmitter<'a> {
    fn_sigs: &'a HashMap<String, FnSig>,
    lambda_decls: &'a HashMap<String, LambdaDecl<'a>>,
    records: &'a HashMap<String, RecordDef>,
    record_names: &'a HashSet<String>,
    io_fns: &'a HashSet<String>,
    int_locals: &'a HashSet<String>,
    program_uses_atan2: bool,
    fn_ret: RustTy,
    uses_io: bool,
    scopes: Vec<HashMap<String, RustTy>>,
    tmp_counter: usize,
}

impl<'a> FnEmitter<'a> {
    fn fresh_tmp(&mut self, prefix: &str) -> String {
        let id = self.tmp_counter;
        self.tmp_counter += 1;
        format!("__{prefix}_{id}")
    }

    fn lookup_var(&self, name: &str) -> Option<&RustTy> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty);
            }
        }
        None
    }

    fn update_var_ty(&mut self, name: &str, ty: RustTy) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = ty;
                return true;
            }
        }
        false
    }

    fn infer_quick_expr_ty(
        &self,
        expr: &Expr,
        local_env: &HashMap<String, RustTy>,
    ) -> Option<RustTy> {
        match expr {
            Expr::Literal(Literal::Number(_)) => Some(RustTy::Num),
            Expr::Literal(Literal::Bool(_)) => Some(RustTy::Bool),
            Expr::Literal(Literal::Text(_)) => Some(RustTy::Text),
            Expr::Ref(n) => self.lookup_var(n).or_else(|| local_env.get(n)).cloned(),
            Expr::UnaryOp {
                op: UnaryOp::Negate,
                ..
            } => Some(RustTy::Num),
            Expr::UnaryOp {
                op: UnaryOp::Not, ..
            } => Some(RustTy::Bool),
            Expr::BinOp { op, left, right } => match op {
                BinOp::Add => {
                    if matches!(
                        self.infer_quick_expr_ty(left, local_env),
                        Some(RustTy::Text)
                    ) || matches!(
                        self.infer_quick_expr_ty(right, local_env),
                        Some(RustTy::Text)
                    ) {
                        Some(RustTy::Text)
                    } else {
                        Some(RustTy::Num)
                    }
                }
                BinOp::Subtract | BinOp::Multiply | BinOp::Divide | BinOp::FloorDiv => {
                    Some(RustTy::Num)
                }
                BinOp::Equals
                | BinOp::NotEquals
                | BinOp::GreaterThan
                | BinOp::LessThan
                | BinOp::GreaterOrEqual
                | BinOp::LessOrEqual
                | BinOp::And
                | BinOp::Or => Some(RustTy::Bool),
                BinOp::Append => self.infer_quick_expr_ty(left, local_env).or_else(|| {
                    self.infer_quick_expr_ty(right, local_env)
                        .map(|t| RustTy::List(Box::new(t)))
                }),
            },
            Expr::Record { type_name, .. } => Some(RustTy::Record(type_name.clone())),
            Expr::List(items) => items
                .first()
                .and_then(|i| self.infer_quick_expr_ty(i, local_env))
                .map(|t| RustTy::List(Box::new(t))),
            Expr::NilCoalesce { default, .. } => self.infer_quick_expr_ty(default, local_env),
            Expr::Ternary {
                then_expr,
                else_expr,
                ..
            } => {
                let t_nil = matches!(then_expr.as_ref(), Expr::Literal(Literal::Nil));
                let e_nil = matches!(else_expr.as_ref(), Expr::Literal(Literal::Nil));
                let t_ty = self.infer_quick_expr_ty(then_expr, local_env);
                let e_ty = self.infer_quick_expr_ty(else_expr, local_env);
                match (t_ty, e_ty) {
                    (Some(a), Some(b)) if a == b => Some(a),
                    (Some(RustTy::Optional(inner)), Some(other))
                    | (Some(other), Some(RustTy::Optional(inner)))
                        if *inner == other =>
                    {
                        Some(RustTy::Optional(inner))
                    }
                    (Some(t), None) if e_nil => Some(match t {
                        RustTy::Optional(_) => t,
                        other => RustTy::Optional(Box::new(other)),
                    }),
                    (None, Some(e)) if t_nil => Some(match e {
                        RustTy::Optional(_) => e,
                        other => RustTy::Optional(Box::new(other)),
                    }),
                    _ => None,
                }
            }
            Expr::Call {
                function,
                args,
                unwrap,
            } => {
                let raw = if let Some(sig) = self.fn_sigs.get(function) {
                    Some(sig.ret.clone())
                } else {
                    match function.as_str() {
                        "str" | "trm" | "upr" | "lwr" | "cat" | "rpl" | "fmt" | "fmt2" => {
                            Some(RustTy::Text)
                        }
                        "has" | "mhas" | "within" => Some(RustTy::Bool),
                        "len" | "sum" | "prod" | "avg" | "abs" | "neg" | "flr" | "cel" | "rou"
                        | "min" | "max" | "clamp" | "mod" | "sqrt" | "log" | "log10" | "log2"
                        | "exp" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2"
                        | "pow" | "pi" | "tau" | "e" => Some(RustTy::Num),
                        "spl" | "chars" => Some(RustTy::List(Box::new(RustTy::Text))),
                        "range" | "rng" => Some(RustTy::List(Box::new(RustTy::Num))),
                        "hd" | "at" if !args.is_empty() => {
                            match self.infer_quick_expr_ty(&args[0], local_env) {
                                Some(RustTy::List(inner)) => Some(*inner),
                                _ => None,
                            }
                        }
                        "tl" | "lst" | "rev" | "srt" | "unq" | "slc" if !args.is_empty() => {
                            self.infer_quick_expr_ty(&args[0], local_env)
                        }
                        "flat" if args.len() == 1 => {
                            match self.infer_quick_expr_ty(&args[0], local_env) {
                                Some(RustTy::List(inner)) => Some(*inner),
                                _ => None,
                            }
                        }
                        "take" | "drop" if args.len() == 2 => {
                            self.infer_quick_expr_ty(&args[1], local_env)
                        }
                        "num" => Some(RustTy::Result(
                            Box::new(RustTy::Num),
                            Box::new(RustTy::Text),
                        )),
                        "rd" | "wr" | "rdin" => Some(RustTy::Result(
                            Box::new(RustTy::Text),
                            Box::new(RustTy::Text),
                        )),
                        "rdinl" => Some(RustTy::Result(
                            Box::new(RustTy::List(Box::new(RustTy::Text))),
                            Box::new(RustTy::Text),
                        )),
                        "default-on-err" if args.len() == 2 => {
                            match self.infer_quick_expr_ty(&args[0], local_env) {
                                Some(RustTy::Result(ok, _)) => Some(*ok),
                                _ => self.infer_quick_expr_ty(&args[1], local_env),
                            }
                        }
                        "mget-or" if args.len() == 3 => {
                            self.infer_quick_expr_ty(&args[2], local_env)
                        }
                        "prnt" if args.len() == 1 => self.infer_quick_expr_ty(&args[0], local_env),
                        _ => None,
                    }
                };
                match unwrap {
                    UnwrapMode::None | UnwrapMode::PipePropagate => raw,
                    UnwrapMode::Propagate | UnwrapMode::Panic => match raw {
                        Some(RustTy::Result(ok, _)) => Some(*ok),
                        Some(RustTy::Optional(inner)) => Some(*inner),
                        other => other,
                    },
                }
            }
            Expr::With { object, .. } => self.infer_quick_expr_ty(object, local_env),
            Expr::Index { object, safe, .. } => match self.infer_quick_expr_ty(object, local_env) {
                Some(RustTy::List(inner)) => Some(if *safe {
                    RustTy::Optional(inner)
                } else {
                    *inner
                }),
                _ => None,
            },
            Expr::Field {
                object,
                field,
                safe,
            } => {
                let obj_ty = self.infer_quick_expr_ty(object, local_env)?;
                let (rname, wrap_opt) = match (obj_ty, *safe) {
                    (RustTy::Record(r), false) => (r, false),
                    (RustTy::Optional(inner), true) => match *inner {
                        RustTy::Record(r) => (r, true),
                        _ => return None,
                    },
                    _ => return None,
                };
                let fty = self
                    .records
                    .get(&rname)?
                    .fields
                    .iter()
                    .find(|(f, _)| f == field)
                    .map(|(_, ty)| ty.clone())?;
                Some(if wrap_opt {
                    RustTy::Optional(Box::new(fty))
                } else {
                    fty
                })
            }
            _ => None,
        }
    }

    /// Infer the concrete `RustTy::Map(K, V)` for a fresh `name = mmap` binding
    /// from its subsequent uses (`mset`, `mget`/`mget-or`, typed calls, return type).
    /// Returns `None` if an `mset` exists whose key/value type cannot yet be resolved,
    /// leaving Rust's own type inference open at the later `insert` call.
    fn infer_mmap_type(
        &self,
        name: &str,
        rest: &[Spanned<Stmt>],
        mode: TailMode<'_>,
    ) -> Option<(RustTy, RustTy)> {
        let mut names = HashSet::new();
        names.insert(name.to_string());
        let mut local_lets = Vec::new();
        let mut msets = Vec::new();
        let mut mgets = Vec::new();
        let mut fn_calls = Vec::new();
        let mut returned = false;
        collect_map_var_hints(
            rest,
            &mut names,
            &mut local_lets,
            &mut msets,
            &mut mgets,
            &mut fn_calls,
            &mut returned,
            matches!(mode, TailMode::Return),
        );

        // 1. Exact type from return type if `m` (or an alias) is returned.
        if returned && let RustTy::Map(k, v) = &self.fn_ret {
            return Some(((**k).clone(), (**v).clone()));
        }
        // 2. Exact type from passing `m` to a user-defined function parameter.
        for (fname, arg_idx) in &fn_calls {
            if let Some(sig) = self.fn_sigs.get(*fname)
                && let Some((_, RustTy::Map(k, v))) = sig.params.get(*arg_idx)
            {
                return Some(((**k).clone(), (**v).clone()));
            }
        }
        // 3. Populate local variable types from subsequent `let` bindings in `rest`.
        let mut local_env: HashMap<String, RustTy> = HashMap::new();
        for _ in 0..4 {
            let mut progress = false;
            for (lhs, rhs) in &local_lets {
                if !local_env.contains_key(*lhs)
                    && let Some(t) = self.infer_quick_expr_ty(rhs, &local_env)
                {
                    local_env.insert((*lhs).to_string(), t);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
        // 4. Infer key/value types from `mset` and `mget`/`mget-or` sites.
        let mut k_ty: Option<RustTy> = None;
        let mut v_ty: Option<RustTy> = None;
        for (k_expr, v_expr) in &msets {
            if k_ty.is_none()
                && let Some(kt) = self.infer_quick_expr_ty(k_expr, &local_env)
                && kt.is_ord_map_key()
            {
                k_ty = Some(kt);
            }
            if v_ty.is_none()
                && let Some(vt) = self.infer_quick_expr_ty(v_expr, &local_env)
            {
                v_ty = Some(if vt == RustTy::Int { RustTy::Num } else { vt });
            }
        }
        for (k_expr, def_opt) in &mgets {
            if k_ty.is_none()
                && let Some(kt) = self.infer_quick_expr_ty(k_expr, &local_env)
                && kt.is_ord_map_key()
            {
                k_ty = Some(kt);
            }
            if v_ty.is_none()
                && let Some(def) = def_opt
                && let Some(vt) = self.infer_quick_expr_ty(def, &local_env)
            {
                v_ty = Some(if vt == RustTy::Int { RustTy::Num } else { vt });
            }
        }
        match (k_ty, v_ty) {
            (Some(k), Some(v)) => Some((k, v)),
            // If a later `mset` or `mget-or` exists but we couldn't statically resolve its
            // key/value type, leave `m` as `MapUnknown` so rustc infers `<K, V>` at the use site.
            _ if !msets.is_empty() || mgets.iter().any(|(_, def)| def.is_some()) => None,
            (k, v) => Some((k.unwrap_or(RustTy::Text), v.unwrap_or(RustTy::Num))),
        }
    }

    fn emit_stmts(
        &mut self,
        stmts: &[Spanned<Stmt>],
        mode: TailMode<'_>,
        indent: usize,
    ) -> Result<String, BackendError> {
        let mut out = String::new();
        let pad = "    ".repeat(indent);

        if stmts.is_empty() {
            if matches!(mode, TailMode::Return) {
                let _ = writeln!(
                    out,
                    "{pad}return {};",
                    self.fn_ret.default_expr(self.records)?
                );
            }
            return Ok(out);
        }

        let last_idx = stmts.len() - 1;
        let mut idx = 0;
        while idx < stmts.len() {
            // Zero-allocation `prnt-u32-le` row-buffer fusion:
            //   row = []
            //   @x a..b { row = += row expr }
            //   prnt-u32-le row
            // when `row` is fresh, not referenced in `expr` or after `idx + 2`,
            // and `expr` has no `/io` side effects.
            if idx + 2 < stmts.len()
                && self.uses_io
                && let Stmt::Let {
                    name: row_name,
                    value: Expr::List(items),
                } = &stmts[idx].node
                && items.is_empty()
                && self.lookup_var(row_name).is_none()
                && let Stmt::ForRange {
                    binding,
                    start,
                    end,
                    step: None,
                    body: loop_body,
                } = &stmts[idx + 1].node
                && loop_body.len() == 1
                && let Stmt::Let {
                    name: lhs_name,
                    value:
                        Expr::BinOp {
                            op: BinOp::Append,
                            left,
                            right: item_expr,
                        },
                } = &loop_body[0].node
                && lhs_name == row_name
                && matches!(left.as_ref(), Expr::Ref(r) if r == row_name)
                && !expr_refs_var(start, row_name)
                && !expr_refs_var(end, row_name)
                && !expr_refs_var(item_expr, row_name)
                && !expr_calls_any(item_expr, self.io_fns)
                && let Stmt::Expr(Expr::Call {
                    function,
                    args,
                    unwrap: UnwrapMode::None,
                }) = &stmts[idx + 2].node
                && function == "prnt-u32-le"
                && args.len() == 1
                && matches!(&args[0], Expr::Ref(r) if r == row_name)
                && !stmts_ref_var(&stmts[idx + 3..], row_name)
            {
                let (s_code, s_ty) = self.emit_expr(start, false)?;
                let (e_code, e_ty) = self.emit_expr(end, false)?;
                if s_ty.is_numeric() && e_ty.is_numeric() {
                    let s_i64 = if s_ty == RustTy::Int {
                        s_code
                    } else {
                        format!("({s_code}) as i64")
                    };
                    let e_i64 = if e_ty == RustTy::Int {
                        e_code
                    } else {
                        format!("({e_code}) as i64")
                    };
                    let s_var = self.fresh_tmp("fs");
                    let e_var = self.fresh_tmp("fe");
                    let cnt_var = self.fresh_tmp("fcnt");
                    let loop_var = self.fresh_tmp("fi");
                    let use_int_loop = matches!(start, Expr::Literal(Literal::Number(a)) if int_spec::is_small_int_lit(*a))
                        && matches!(end, Expr::Literal(Literal::Number(b)) if int_spec::is_small_int_lit(*b));

                    let _ = writeln!(out, "{pad}{{");
                    let _ = writeln!(out, "{pad}    let {s_var}: i64 = {s_i64};");
                    let _ = writeln!(out, "{pad}    let {e_var}: i64 = {e_i64};");
                    let _ = writeln!(
                        out,
                        "{pad}    let {cnt_var}: usize = ({e_var} - {s_var}).max(0) as usize;"
                    );
                    let _ = writeln!(out, "{pad}    __ilo_out.buf.reserve({cnt_var} * 4);");
                    let _ = writeln!(out, "{pad}    for {loop_var} in {s_var}..{e_var} {{");
                    self.scopes.push(HashMap::new());
                    if use_int_loop {
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(binding.clone(), RustTy::Int);
                        let _ = writeln!(
                            out,
                            "{pad}        let mut {}: i64 = {loop_var};",
                            var_ident(binding)
                        );
                    } else {
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(binding.clone(), RustTy::Num);
                        let _ = writeln!(
                            out,
                            "{pad}        let mut {}: f64 = {loop_var} as f64;",
                            var_ident(binding)
                        );
                    }
                    let (item_code, item_ty) = self.emit_expr(item_expr, false)?;
                    self.scopes.pop();
                    if !item_ty.is_numeric() {
                        return Err(unsupported("prnt_u32_le_non_num_list"));
                    }
                    let u32_expr = if item_ty == RustTy::Int {
                        format!("(({item_code}).clamp(0, u32::MAX as i64) as u32)")
                    } else {
                        format!("(({item_code}) as u32)")
                    };
                    let _ = writeln!(
                        out,
                        "{pad}        __ilo_out.buf.extend_from_slice(&{u32_expr}.to_le_bytes());"
                    );
                    let _ = writeln!(out, "{pad}    }}");
                    let _ = writeln!(out, "{pad}    __ilo_out.maybe_flush();");
                    let fused_mode = if idx + 2 == last_idx {
                        mode
                    } else {
                        TailMode::Discard
                    };
                    match fused_mode {
                        TailMode::Discard => {}
                        TailMode::Return => {
                            let bytes_expr = format!("(({cnt_var} * 4) as f64)");
                            let coerced = coerce_expr(bytes_expr, &RustTy::Num, &self.fn_ret)?;
                            let _ = writeln!(out, "{pad}    return {coerced};");
                        }
                        TailMode::Assign(acc) => {
                            if ty_matches_ret(&RustTy::Num, &self.fn_ret) {
                                let bytes_expr = format!("(({cnt_var} * 4) as f64)");
                                let coerced = coerce_expr(bytes_expr, &RustTy::Num, &self.fn_ret)?;
                                let _ = writeln!(out, "{pad}    {acc} = {coerced};");
                            }
                        }
                    }
                    let _ = writeln!(out, "{pad}}}");
                    idx += 3;
                    continue;
                }
            }

            let spanned = &stmts[idx];
            let stmt_mode = if idx == last_idx {
                mode
            } else {
                TailMode::Discard
            };
            // Resolve `m = mmap` to a concrete `BTreeMap<K, V>` from subsequent
            // `mset` / `mget` / typed-call / return uses so reads before `mset`
            // (including inside loops) always emit real lookups with the right type.
            if stmt_mode.is_discard()
                && let Stmt::Let {
                    name,
                    value:
                        Expr::Call {
                            function,
                            args,
                            unwrap: UnwrapMode::None,
                        },
                } = &spanned.node
                && function == "mmap"
                && args.is_empty()
                && self.lookup_var(name).is_none()
                && let Some((k_ty, v_ty)) = self.infer_mmap_type(name, &stmts[idx + 1..], mode)
            {
                let map_ty = RustTy::Map(Box::new(k_ty.clone()), Box::new(v_ty.clone()));
                self.scopes.last_mut().unwrap().insert(name.clone(), map_ty);
                let _ = writeln!(
                    out,
                    "{pad}let mut {}: std::collections::BTreeMap<{}, {}> = std::collections::BTreeMap::new();",
                    var_ident(name),
                    k_ty.rust_type_str()?,
                    v_ty.rust_type_str()?
                );
                idx += 1;
                continue;
            }
            // Pre-size `xs = []` when immediately followed by a unit-step ForRange loop
            // whose bounds are side-effect-free, avoiding repeated Vec reallocations.
            if stmt_mode.is_discard()
                && let Stmt::Let {
                    name,
                    value: Expr::List(items),
                } = &spanned.node
                && items.is_empty()
                && self.lookup_var(name).is_none()
                && let Some(next_stmt) = stmts.get(idx + 1)
                && let Stmt::ForRange {
                    start,
                    end,
                    step: None,
                    ..
                } = &next_stmt.node
                && is_pure_bound_expr(start)
                && is_pure_bound_expr(end)
                && let (Ok((s_code, s_ty)), Ok((e_code, e_ty))) =
                    (self.emit_expr(start, false), self.emit_expr(end, false))
                && s_ty.is_numeric()
                && e_ty.is_numeric()
            {
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), RustTy::ListUnknown);
                let _ = writeln!(
                    out,
                    "{pad}let mut {} = Vec::with_capacity((((({e_code}) as i64) - (({s_code}) as i64)).clamp(0, 1 << 20)) as usize);",
                    var_ident(name)
                );
                idx += 1;
                continue;
            }
            let chunk = self.emit_stmt(&spanned.node, stmt_mode, indent)?;
            out.push_str(&chunk);
            idx += 1;
        }
        Ok(out)
    }

    fn emit_tail_var(
        &self,
        var_name: &str,
        var_ty: &RustTy,
        mode: TailMode<'_>,
        pad: &str,
        out: &mut String,
    ) -> Result<(), BackendError> {
        let val = if var_ty.is_copy() {
            var_name.to_string()
        } else {
            format!("{var_name}.clone()")
        };
        match mode {
            TailMode::Discard => {}
            TailMode::Return => {
                let coerced = coerce_expr(val, var_ty, &self.fn_ret)?;
                let _ = writeln!(out, "{pad}return {coerced};");
            }
            TailMode::Assign(acc) => {
                if ty_matches_ret(var_ty, &self.fn_ret) {
                    let coerced = coerce_expr(val, var_ty, &self.fn_ret)?;
                    let _ = writeln!(out, "{pad}{acc} = {coerced};");
                }
            }
        }
        Ok(())
    }

    fn emit_stmt(
        &mut self,
        stmt: &Stmt,
        mode: TailMode<'_>,
        indent: usize,
    ) -> Result<String, BackendError> {
        let pad = "    ".repeat(indent);
        let mut out = String::new();

        match stmt {
            Stmt::Let { name, value } => {
                // Fast-path peephole: `name = += name item` → `v_name.push(item);`
                if let Expr::BinOp {
                    op: BinOp::Append,
                    left,
                    right,
                } = value
                    && let Expr::Ref(lhs_name) = left.as_ref()
                    && lhs_name == name
                    && let Some(existing_ty) = self.lookup_var(name).cloned()
                    && matches!(existing_ty, RustTy::List(_) | RustTy::ListUnknown)
                {
                    let hint = match &existing_ty {
                        RustTy::List(inner) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let (item_code, item_ty) = self.emit_expr_hint(right, true, hint)?;
                    let (final_ty, final_item) = match &existing_ty {
                        RustTy::ListUnknown => {
                            let t = RustTy::List(Box::new(item_ty));
                            self.update_var_ty(name, t.clone());
                            (t, item_code)
                        }
                        RustTy::List(inner) => {
                            let coerced = coerce_expr(item_code, &item_ty, inner)?;
                            (existing_ty, coerced)
                        }
                        _ => unreachable!(),
                    };
                    let ident = var_ident(name);
                    let _ = writeln!(out, "{pad}{ident}.push({final_item});");
                    self.emit_tail_var(&ident, &final_ty, mode, &pad, &mut out)?;
                    return Ok(out);
                }

                // Fast-path peephole: `m = mset m k v` → `v_m.insert(k, v);`
                if let Expr::Call {
                    function,
                    args,
                    unwrap: UnwrapMode::None,
                } = value
                    && function == "mset"
                    && args.len() == 3
                    && let Expr::Ref(lhs_name) = &args[0]
                    && lhs_name == name
                    && let Some(existing_ty) = self.lookup_var(name).cloned()
                    && matches!(existing_ty, RustTy::Map(_, _) | RustTy::MapUnknown)
                {
                    let (k_hint, v_hint) = match &existing_ty {
                        RustTy::Map(k, v) => (Some(k.as_ref()), Some(v.as_ref())),
                        _ => (None, None),
                    };
                    let (k_code, k_ty) = self.emit_expr_hint(&args[1], true, k_hint)?;
                    let (v_code, v_ty) = self.emit_expr_hint(&args[2], true, v_hint)?;
                    if !k_ty.is_ord_map_key() {
                        return Err(unsupported(format!("map_key:{k_ty:?}")));
                    }
                    let (final_ty, fk, fv) = match &existing_ty {
                        RustTy::MapUnknown => {
                            let t = RustTy::Map(Box::new(k_ty), Box::new(v_ty));
                            self.update_var_ty(name, t.clone());
                            (t, k_code, v_code)
                        }
                        RustTy::Map(ek, ev) => {
                            let ck = coerce_expr(k_code, &k_ty, ek)?;
                            let cv = coerce_expr(v_code, &v_ty, ev)?;
                            (existing_ty, ck, cv)
                        }
                        _ => unreachable!(),
                    };
                    let ident = var_ident(name);
                    let _ = writeln!(out, "{pad}{ident}.insert({fk}, {fv});");
                    self.emit_tail_var(&ident, &final_ty, mode, &pad, &mut out)?;
                    return Ok(out);
                }

                let existing_opt = self.lookup_var(name).cloned();
                let int_hint = if existing_opt.is_none() && self.int_locals.contains(name) {
                    Some(RustTy::Int)
                } else {
                    None
                };
                let hint = existing_opt.as_ref().or(int_hint.as_ref());
                let (val_code, val_ty) = self.emit_expr_hint(value, true, hint)?;
                let final_ty = if let Some(existing_ty) = existing_opt {
                    let compatible = existing_ty == val_ty
                        || matches!(
                            (&existing_ty, &val_ty),
                            (RustTy::List(_), RustTy::ListUnknown)
                                | (RustTy::ListUnknown, RustTy::List(_))
                                | (RustTy::Map(_, _), RustTy::MapUnknown)
                                | (RustTy::MapUnknown, RustTy::Map(_, _))
                                | (RustTy::Optional(_), RustTy::NilUnknown)
                                | (RustTy::Num, RustTy::Int)
                        )
                        || matches!((&existing_ty, &val_ty), (RustTy::List(a), RustTy::List(b)) if **a == RustTy::Num && **b == RustTy::Int)
                        || matches!((&existing_ty, &val_ty), (RustTy::Optional(a), RustTy::Optional(b)) if **a == RustTy::Num && **b == RustTy::Int)
                        || matches!(&existing_ty, RustTy::Optional(inner) if **inner == val_ty || (**inner == RustTy::Num && val_ty == RustTy::Int));
                    if compatible {
                        let resolved = match (&existing_ty, &val_ty) {
                            (RustTy::ListUnknown, RustTy::List(_))
                            | (RustTy::MapUnknown, RustTy::Map(_, _)) => {
                                self.update_var_ty(name, val_ty.clone());
                                val_ty.clone()
                            }
                            _ => existing_ty,
                        };
                        let coerced = coerce_expr(val_code, &val_ty, &resolved)?;
                        let _ = writeln!(out, "{pad}{} = {coerced};", var_ident(name));
                        resolved
                    } else {
                        // Type changed in current scope — shadow with a fresh binding.
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(name.clone(), val_ty.clone());
                        let _ = writeln!(out, "{pad}let mut {} = {val_code};", var_ident(name));
                        val_ty
                    }
                } else {
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(name.clone(), val_ty.clone());
                    let _ = writeln!(out, "{pad}let mut {} = {val_code};", var_ident(name));
                    val_ty
                };
                let ident = var_ident(name);
                self.emit_tail_var(&ident, &final_ty, mode, &pad, &mut out)?;
            }
            Stmt::Destructure { bindings, value } => {
                let (val_code, val_ty) = self.emit_expr(value, false)?;
                let RustTy::Record(rname) = val_ty else {
                    return Err(unsupported("destructure_non_record"));
                };
                let def = self
                    .records
                    .get(&rname)
                    .ok_or_else(|| unsupported(format!("unknown_record:{rname}")))?
                    .clone();
                let tmp = self.fresh_tmp("rec");
                let _ = writeln!(out, "{pad}let {tmp} = &({val_code});");
                for b in bindings {
                    let (_, fty) =
                        def.fields
                            .iter()
                            .find(|(fname, _)| fname == b)
                            .ok_or_else(|| {
                                unsupported(format!("destructure_missing_field:{rname}.{b}"))
                            })?;
                    let rhs = if fty.is_copy() {
                        format!("{tmp}.{}", field_ident(b))
                    } else {
                        format!("{tmp}.{}.clone()", field_ident(b))
                    };
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(b.clone(), fty.clone());
                    let _ = writeln!(out, "{pad}let mut {} = {rhs};", var_ident(b));
                }
                if matches!(mode, TailMode::Return) {
                    let _ = writeln!(
                        out,
                        "{pad}return {};",
                        self.fn_ret.default_expr(self.records)?
                    );
                }
            }
            Stmt::Return(expr) => {
                let ret_ty = self.fn_ret.clone();
                let (code, ty) = self.emit_expr_hint(expr, true, Some(&ret_ty))?;
                let coerced = coerce_expr(code, &ty, &ret_ty)?;
                let _ = writeln!(out, "{pad}return {coerced};");
            }
            Stmt::Break(None) => {
                let _ = writeln!(out, "{pad}break;");
            }
            Stmt::Break(Some(_)) => {
                return Err(unsupported("break_with_value"));
            }
            Stmt::Continue => {
                let _ = writeln!(out, "{pad}continue;");
            }
            Stmt::Guard {
                condition,
                negated,
                body,
                else_body,
                braceless,
            } => {
                let cond_code = self.emit_bool_cond(condition, *negated)?;
                if let Some(else_b) = else_body {
                    let _ = writeln!(out, "{pad}if {cond_code} {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(body, mode, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}} else {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(else_b, mode, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                } else if *braceless {
                    let _ = writeln!(out, "{pad}if {cond_code} {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(body, TailMode::Return, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                    if matches!(mode, TailMode::Return) {
                        let _ = writeln!(
                            out,
                            "{pad}return {};",
                            self.fn_ret.default_expr(self.records)?
                        );
                    }
                } else {
                    let _ = writeln!(out, "{pad}if {cond_code} {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(body, mode, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                    if matches!(mode, TailMode::Return) {
                        let _ = writeln!(
                            out,
                            "{pad}return {};",
                            self.fn_ret.default_expr(self.records)?
                        );
                    }
                }
            }
            Stmt::ForRange {
                binding,
                start,
                end,
                step,
                body,
            } => {
                let (start_code, start_ty) = self.emit_expr(start, false)?;
                let (end_code, end_ty) = self.emit_expr(end, false)?;
                if !start_ty.is_numeric() || !end_ty.is_numeric() {
                    return Err(unsupported("non_numeric_range"));
                }
                let start_i64 = if start_ty == RustTy::Int {
                    start_code
                } else {
                    format!("({start_code}) as i64")
                };
                let end_i64 = if end_ty == RustTy::Int {
                    end_code
                } else {
                    format!("({end_code}) as i64")
                };
                let loop_acc = if mode.is_discard() {
                    None
                } else {
                    let acc = self.fresh_tmp("loop_last");
                    let _ = writeln!(
                        out,
                        "{pad}let mut {acc}: {} = {};",
                        self.fn_ret.rust_type_str()?,
                        self.fn_ret.default_expr(self.records)?
                    );
                    Some(acc)
                };
                let body_mode = match loop_acc.as_deref() {
                    Some(acc) => TailMode::Assign(acc),
                    None => TailMode::Discard,
                };
                let loop_var = self.fresh_tmp("i");
                let use_int_binding = step.is_none()
                    && matches!(start, Expr::Literal(Literal::Number(a)) if int_spec::is_small_int_lit(*a))
                    && matches!(end, Expr::Literal(Literal::Number(b)) if int_spec::is_small_int_lit(*b))
                    && !stmts_reassign_var(body, binding);

                if let Some(step_expr) = step {
                    let (step_code, step_ty) = self.emit_expr(step_expr, false)?;
                    if !step_ty.is_numeric() {
                        return Err(unsupported("non_numeric_range_step"));
                    }
                    let next_var = self.fresh_tmp("next");
                    let end_var = self.fresh_tmp("end");
                    let step_var = self.fresh_tmp("step");
                    let _ = writeln!(out, "{pad}{{");
                    let _ = writeln!(out, "{pad}    let mut {next_var}: i64 = {start_i64};");
                    let _ = writeln!(out, "{pad}    let {end_var}: i64 = {end_i64};");
                    let _ = writeln!(out, "{pad}    let {step_var}: i64 = ({step_code}) as i64;");
                    let _ = writeln!(out, "{pad}    while {next_var} < {end_var} {{");
                    let _ = writeln!(out, "{pad}        let {loop_var}: i64 = {next_var};");
                    let _ = writeln!(
                        out,
                        "{pad}        {next_var} = {next_var}.wrapping_add({step_var});"
                    );
                    self.scopes.push(HashMap::new());
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(binding.clone(), RustTy::Num);
                    let _ = writeln!(
                        out,
                        "{pad}        let mut {}: f64 = {loop_var} as f64;",
                        var_ident(binding)
                    );
                    out.push_str(&self.emit_stmts(body, body_mode, indent + 2)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}    }}");
                    let _ = writeln!(out, "{pad}}}");
                } else {
                    let _ = writeln!(out, "{pad}for {loop_var} in ({start_i64})..({end_i64}) {{");
                    self.scopes.push(HashMap::new());
                    if use_int_binding {
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(binding.clone(), RustTy::Int);
                        let _ = writeln!(
                            out,
                            "{pad}    let mut {}: i64 = {loop_var};",
                            var_ident(binding)
                        );
                    } else {
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(binding.clone(), RustTy::Num);
                        let _ = writeln!(
                            out,
                            "{pad}    let mut {}: f64 = {loop_var} as f64;",
                            var_ident(binding)
                        );
                    }
                    out.push_str(&self.emit_stmts(body, body_mode, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                }
                if let Some(acc) = loop_acc {
                    match mode {
                        TailMode::Return => {
                            let _ = writeln!(out, "{pad}return {acc};");
                        }
                        TailMode::Assign(outer) => {
                            let _ = writeln!(out, "{pad}{outer} = {acc};");
                        }
                        TailMode::Discard => {}
                    }
                }
            }
            Stmt::ForEach {
                binding,
                collection,
                body,
            } => {
                let (coll_code, coll_ty) = self.emit_expr(collection, false)?;
                let (elem_ty, iter_expr) = match coll_ty {
                    RustTy::List(inner) => {
                        let expr = if matches!(collection, Expr::Ref(_)) {
                            format!("({coll_code}).clone().into_iter()")
                        } else {
                            format!("({coll_code}).into_iter()")
                        };
                        (*inner, expr)
                    }
                    RustTy::ListUnknown => {
                        let expr = if matches!(collection, Expr::Ref(_)) {
                            format!(
                                "{{ let __c: Vec<f64> = ({coll_code}).clone(); __c }}.into_iter()"
                            )
                        } else {
                            format!("{{ let __c: Vec<f64> = ({coll_code}); __c }}.into_iter()")
                        };
                        (RustTy::Num, expr)
                    }
                    _ => return Err(unsupported("foreach_non_list")),
                };
                let loop_acc = if mode.is_discard() {
                    None
                } else {
                    let acc = self.fresh_tmp("loop_last");
                    let _ = writeln!(
                        out,
                        "{pad}let mut {acc}: {} = {};",
                        self.fn_ret.rust_type_str()?,
                        self.fn_ret.default_expr(self.records)?
                    );
                    Some(acc)
                };
                let body_mode = match loop_acc.as_deref() {
                    Some(acc) => TailMode::Assign(acc),
                    None => TailMode::Discard,
                };
                let _ = writeln!(out, "{pad}for mut {} in {iter_expr} {{", var_ident(binding));
                self.scopes.push(HashMap::new());
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(binding.clone(), elem_ty);
                out.push_str(&self.emit_stmts(body, body_mode, indent + 1)?);
                self.scopes.pop();
                let _ = writeln!(out, "{pad}}}");
                if let Some(acc) = loop_acc {
                    match mode {
                        TailMode::Return => {
                            let _ = writeln!(out, "{pad}return {acc};");
                        }
                        TailMode::Assign(outer) => {
                            let _ = writeln!(out, "{pad}{outer} = {acc};");
                        }
                        TailMode::Discard => {}
                    }
                }
            }
            Stmt::While { condition, body } => {
                let cond_code = self.emit_bool_cond(condition, false)?;
                let loop_acc = if mode.is_discard() {
                    None
                } else {
                    let acc = self.fresh_tmp("loop_last");
                    let _ = writeln!(
                        out,
                        "{pad}let mut {acc}: {} = {};",
                        self.fn_ret.rust_type_str()?,
                        self.fn_ret.default_expr(self.records)?
                    );
                    Some(acc)
                };
                let body_mode = match loop_acc.as_deref() {
                    Some(acc) => TailMode::Assign(acc),
                    None => TailMode::Discard,
                };
                let _ = writeln!(out, "{pad}while {cond_code} {{");
                self.scopes.push(HashMap::new());
                out.push_str(&self.emit_stmts(body, body_mode, indent + 1)?);
                self.scopes.pop();
                let _ = writeln!(out, "{pad}}}");
                if let Some(acc) = loop_acc {
                    match mode {
                        TailMode::Return => {
                            let _ = writeln!(out, "{pad}return {acc};");
                        }
                        TailMode::Assign(outer) => {
                            let _ = writeln!(out, "{pad}{outer} = {acc};");
                        }
                        TailMode::Discard => {}
                    }
                }
            }
            Stmt::Match { subject, arms } => {
                let Some(subj) = subject else {
                    return Err(unsupported("match_no_subject"));
                };
                out.push_str(&self.emit_match_stmt(subj, arms, mode, indent)?);
            }
            Stmt::Expr(expr) => {
                let need_owned = !mode.is_discard();
                let hint = if need_owned {
                    Some(self.fn_ret.clone())
                } else {
                    None
                };
                let (code, ty) = self.emit_expr_hint(expr, need_owned, hint.as_ref())?;
                match mode {
                    TailMode::Discard => {
                        if ty == RustTy::ListUnknown {
                            let _ = writeln!(out, "{pad}let _: Vec<f64> = {code};");
                        } else if ty == RustTy::NilUnknown {
                            let _ = writeln!(out, "{pad}let _: Option<f64> = {code};");
                        } else if ty == RustTy::MapUnknown {
                            let _ = writeln!(
                                out,
                                "{pad}let _: std::collections::BTreeMap<String, f64> = {code};"
                            );
                        } else {
                            let _ = writeln!(out, "{pad}let _ = {code};");
                        }
                    }
                    TailMode::Return => {
                        let coerced = coerce_expr(code, &ty, &self.fn_ret)?;
                        let _ = writeln!(out, "{pad}return {coerced};");
                    }
                    TailMode::Assign(acc) => {
                        if ty_matches_ret(&ty, &self.fn_ret) {
                            let coerced = coerce_expr(code, &ty, &self.fn_ret)?;
                            let _ = writeln!(out, "{pad}{acc} = {coerced};");
                        } else if ty == RustTy::ListUnknown {
                            let _ = writeln!(out, "{pad}let _: Vec<f64> = {code};");
                        } else {
                            let _ = writeln!(out, "{pad}let _ = {code};");
                        }
                    }
                }
            }
            Stmt::Defer { .. } => return Err(unsupported("defer")),
        }

        Ok(out)
    }

    fn emit_match_stmt(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        mode: TailMode<'_>,
        indent: usize,
    ) -> Result<String, BackendError> {
        let pad = "    ".repeat(indent);
        let mut out = String::new();
        let (subj_code, subj_ty) = self.emit_expr(subject, true)?;
        let subj_var = self.fresh_tmp("m");
        let _ = writeln!(out, "{pad}let {subj_var} = {subj_code};");

        if subj_ty == RustTy::Num {
            // Rust 2024 disallows float literal patterns in `match`; lower to `if / else if / else`.
            let mut has_catchall = false;
            for (i, arm) in arms.iter().enumerate() {
                let kw = if i == 0 { "if" } else { "} else if" };
                match &arm.pattern {
                    Pattern::Wildcard => {
                        has_catchall = true;
                        if i == 0 {
                            let _ = writeln!(out, "{pad}{{");
                        } else {
                            let _ = writeln!(out, "{pad}}} else {{");
                        }
                        self.scopes.push(HashMap::new());
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert("_".to_string(), RustTy::Num);
                        let _ = writeln!(out, "{pad}    let mut {} = {subj_var};", var_ident("_"));
                        out.push_str(&self.emit_stmts(&arm.body, mode, indent + 1)?);
                        self.scopes.pop();
                        break;
                    }
                    pat => {
                        let cond = self.emit_float_pat_cond(&subj_var, pat)?;
                        let _ = writeln!(out, "{pad}{kw} {cond} {{");
                        self.scopes.push(HashMap::new());
                        out.push_str(&self.emit_stmts(&arm.body, mode, indent + 1)?);
                        self.scopes.pop();
                    }
                }
            }
            if !arms.is_empty() {
                let _ = writeln!(out, "{pad}}}");
            }
            if !has_catchall && matches!(mode, TailMode::Return) {
                let _ = writeln!(
                    out,
                    "{pad}return {};",
                    self.fn_ret.default_expr(self.records)?
                );
            }
            return Ok(out);
        }

        let match_head = if subj_ty == RustTy::Text {
            format!("{subj_var}.as_str()")
        } else {
            subj_var.clone()
        };
        let _ = writeln!(out, "{pad}match {match_head} {{");
        let mut has_exhaustive_wild = false;
        let mut saw_ok = false;
        let mut saw_err = false;
        let mut saw_some = false;
        let mut saw_none = false;

        for arm in arms {
            let mut arm_bindings: Vec<(String, RustTy)> = Vec::new();
            let is_wild = matches!(arm.pattern, Pattern::Wildcard);
            let pat_str = if is_wild {
                has_exhaustive_wild = true;
                arm_bindings.push(("_".to_string(), subj_ty.clone()));
                if subj_ty == RustTy::Text {
                    "_".to_string()
                } else {
                    format!("mut {}", var_ident("_"))
                }
            } else {
                let p = self.emit_rust_pattern(&arm.pattern, &subj_ty, &mut arm_bindings)?;
                match &arm.pattern {
                    Pattern::Ok(_) => saw_ok = true,
                    Pattern::Err(_) => saw_err = true,
                    Pattern::Literal(Literal::Nil) => saw_none = true,
                    Pattern::Literal(_) if matches!(subj_ty, RustTy::Optional(_)) => {
                        saw_some = true
                    }
                    _ => {}
                }
                p
            };
            let _ = writeln!(out, "{pad}    {pat_str} => {{");
            self.scopes.push(HashMap::new());
            for (bname, bty) in arm_bindings {
                self.scopes.last_mut().unwrap().insert(bname, bty);
            }
            if is_wild && subj_ty == RustTy::Text {
                let _ = writeln!(
                    out,
                    "{pad}        let mut {} = {subj_var}.clone();",
                    var_ident("_")
                );
            }
            out.push_str(&self.emit_stmts(&arm.body, mode, indent + 2)?);
            self.scopes.pop();
            let _ = writeln!(out, "{pad}    }}");
        }
        let is_exhaustive = has_exhaustive_wild
            || (matches!(subj_ty, RustTy::Result(_, _)) && saw_ok && saw_err)
            || (matches!(subj_ty, RustTy::Optional(_))
                && saw_some
                && saw_none
                && has_exhaustive_wild);
        if !is_exhaustive {
            let _ = writeln!(out, "{pad}    _ => {{");
            if matches!(mode, TailMode::Return) {
                let _ = writeln!(
                    out,
                    "{pad}        return {};",
                    self.fn_ret.default_expr(self.records)?
                );
            }
            let _ = writeln!(out, "{pad}    }}");
        }
        let _ = writeln!(out, "{pad}}}");
        Ok(out)
    }

    fn emit_float_pat_cond(&self, subj_var: &str, pat: &Pattern) -> Result<String, BackendError> {
        match pat {
            Pattern::Literal(Literal::Number(n)) if n.is_finite() => {
                Ok(format!("({subj_var} == {n:?}_f64)"))
            }
            Pattern::Or(alts) => {
                let mut parts = Vec::with_capacity(alts.len());
                for a in alts {
                    parts.push(self.emit_float_pat_cond(subj_var, a)?);
                }
                Ok(format!("({})", parts.join(" || ")))
            }
            other => Err(unsupported(format!("float_match_pattern:{other:?}"))),
        }
    }

    fn emit_rust_pattern(
        &self,
        pat: &Pattern,
        subj_ty: &RustTy,
        bindings: &mut Vec<(String, RustTy)>,
    ) -> Result<String, BackendError> {
        match pat {
            Pattern::Wildcard => Ok("_".to_string()),
            Pattern::Ok(name) => {
                let RustTy::Result(ok_ty, _) = subj_ty else {
                    return Err(unsupported("ok_pattern_non_result"));
                };
                bindings.push((name.clone(), (**ok_ty).clone()));
                Ok(format!("Ok(mut {})", var_ident(name)))
            }
            Pattern::Err(name) => {
                let RustTy::Result(_, err_ty) = subj_ty else {
                    return Err(unsupported("err_pattern_non_result"));
                };
                bindings.push((name.clone(), (**err_ty).clone()));
                Ok(format!("Err(mut {})", var_ident(name)))
            }
            Pattern::Literal(lit) => match (lit, subj_ty) {
                (Literal::Nil, RustTy::Optional(_) | RustTy::NilUnknown) => Ok("None".to_string()),
                (Literal::Number(n), RustTy::Int) => {
                    let i = int_spec::exact_int_lit(*n)
                        .ok_or_else(|| unsupported("non_int_pattern"))?;
                    Ok(format!("{i}_i64"))
                }
                (Literal::Bool(b), RustTy::Bool) => Ok(if *b { "true" } else { "false" }.into()),
                (Literal::Text(s), RustTy::Text) => Ok(format!("{s:?}")),
                (Literal::Number(n), RustTy::Optional(inner)) if **inner == RustTy::Int => {
                    let i = int_spec::exact_int_lit(*n)
                        .ok_or_else(|| unsupported("non_int_pattern"))?;
                    Ok(format!("Some({i}_i64)"))
                }
                (Literal::Bool(b), RustTy::Optional(inner)) if **inner == RustTy::Bool => {
                    Ok(format!("Some({})", if *b { "true" } else { "false" }))
                }
                _ => Err(unsupported(format!("match_lit:{lit:?}:{subj_ty:?}"))),
            },
            Pattern::Or(alts) => {
                let mut parts = Vec::with_capacity(alts.len());
                for a in alts {
                    parts.push(self.emit_rust_pattern(a, subj_ty, bindings)?);
                }
                Ok(parts.join(" | "))
            }
            other => Err(unsupported(format!("match_pattern:{other:?}"))),
        }
    }

    fn emit_bool_cond(&mut self, expr: &Expr, negated: bool) -> Result<String, BackendError> {
        let (code, ty) = self.emit_expr(expr, false)?;
        let b = match ty {
            RustTy::Bool => code,
            RustTy::Int => format!("(({code}) != 0_i64)"),
            RustTy::Num => format!("(({code}) != 0.0)"),
            RustTy::Text => format!("(!({code}).is_empty())"),
            RustTy::List(_) => format!("(!({code}).is_empty())"),
            RustTy::ListUnknown => format!("(__ilo_len_f64(&({code})) != 0.0)"),
            RustTy::Optional(_) | RustTy::NilUnknown => format!("(({code}).is_some())"),
            RustTy::Result(_, _) => format!("(({code}).is_ok())"),
            RustTy::Map(_, _) | RustTy::MapUnknown => format!("(!({code}).is_empty())"),
            RustTy::Record(_) => "true".to_string(),
        };
        if negated {
            Ok(format!("!({b})"))
        } else {
            Ok(b)
        }
    }

    fn emit_expr(&mut self, expr: &Expr, owned: bool) -> Result<(String, RustTy), BackendError> {
        self.emit_expr_hint(expr, owned, None)
    }

    fn emit_expr_hint(
        &mut self,
        expr: &Expr,
        owned: bool,
        expected: Option<&RustTy>,
    ) -> Result<(String, RustTy), BackendError> {
        match expr {
            Expr::Literal(lit) => match lit {
                Literal::Number(n) => {
                    if !n.is_finite() {
                        return Err(unsupported("non_finite_literal"));
                    }
                    if matches!(expected, Some(RustTy::Int))
                        && let Some(iv) = int_spec::exact_int_lit(*n)
                    {
                        return Ok((format!("{iv}_i64"), RustTy::Int));
                    }
                    if matches!(expected, Some(RustTy::Optional(inner)) if **inner == RustTy::Int)
                        && let Some(iv) = int_spec::exact_int_lit(*n)
                    {
                        return Ok((format!("{iv}_i64"), RustTy::Int));
                    }
                    Ok((format!("{n:?}_f64"), RustTy::Num))
                }
                Literal::Bool(b) => Ok((if *b { "true" } else { "false" }.into(), RustTy::Bool)),
                Literal::Text(s) => Ok((format!("{s:?}.to_string()"), RustTy::Text)),
                Literal::Nil => {
                    if let Some(opt @ RustTy::Optional(_)) = expected {
                        Ok(("None".to_string(), opt.clone()))
                    } else {
                        Ok(("Option::<f64>::None".to_string(), RustTy::NilUnknown))
                    }
                }
            },
            Expr::Ref(name) => {
                if name == "nil" && self.lookup_var(name).is_none() {
                    if let Some(opt @ RustTy::Optional(_)) = expected {
                        return Ok(("None".to_string(), opt.clone()));
                    } else {
                        return Ok(("Option::<f64>::None".to_string(), RustTy::NilUnknown));
                    }
                }
                let ty = self
                    .lookup_var(name)
                    .cloned()
                    .ok_or_else(|| unsupported(format!("unknown_ref:{name}")))?;
                let ident = var_ident(name);
                if owned && !ty.is_copy() {
                    Ok((format!("{ident}.clone()"), ty))
                } else {
                    Ok((ident, ty))
                }
            }
            Expr::UnaryOp { op, operand } => match op {
                UnaryOp::Not => {
                    let b = self.emit_bool_cond(operand, true)?;
                    Ok((b, RustTy::Bool))
                }
                UnaryOp::Negate => {
                    let (code, ty) = self.emit_expr_hint(operand, false, expected)?;
                    match ty {
                        RustTy::Int => Ok((format!("(-({code}))"), RustTy::Int)),
                        RustTy::Num => Ok((format!("(-({code}))"), RustTy::Num)),
                        _ => Err(unsupported("negate_non_num")),
                    }
                }
            },
            Expr::BinOp { op, left, right } => self.emit_binop(op, left, right, expected),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let cond = self.emit_bool_cond(condition, false)?;
                let (t_code, t_ty) = self.emit_expr_hint(then_expr, owned, expected)?;
                let (e_code, e_ty) = self.emit_expr_hint(else_expr, owned, expected)?;
                let (fc_t, fc_e, res_ty) = match (&t_ty, &e_ty) {
                    (RustTy::Int, RustTy::Num) => {
                        (format!("(({t_code}) as f64)"), e_code, RustTy::Num)
                    }
                    (RustTy::Num, RustTy::Int) => {
                        (t_code, format!("(({e_code}) as f64)"), RustTy::Num)
                    }
                    (RustTy::ListUnknown, other) => (t_code, e_code, other.clone()),
                    (other, RustTy::ListUnknown) => (t_code, e_code, other.clone()),
                    (RustTy::NilUnknown, opt @ RustTy::Optional(_)) => (
                        format!("{{ let _ = ({t_code}); None }}"),
                        e_code,
                        opt.clone(),
                    ),
                    (opt @ RustTy::Optional(_), RustTy::NilUnknown) => (
                        t_code,
                        format!("{{ let _ = ({e_code}); None }}"),
                        opt.clone(),
                    ),
                    (RustTy::Optional(a), RustTy::Optional(b))
                        if **a == RustTy::Int && **b == RustTy::Num =>
                    {
                        (
                            format!("({t_code}).map(|__x| __x as f64)"),
                            e_code,
                            RustTy::Optional(Box::new(RustTy::Num)),
                        )
                    }
                    (RustTy::Optional(a), RustTy::Optional(b))
                        if **a == RustTy::Num && **b == RustTy::Int =>
                    {
                        (
                            t_code,
                            format!("({e_code}).map(|__x| __x as f64)"),
                            RustTy::Optional(Box::new(RustTy::Num)),
                        )
                    }
                    (RustTy::Optional(a), b)
                        if !matches!(b, RustTy::Optional(_) | RustTy::NilUnknown) =>
                    {
                        let coerced_e = coerce_expr(e_code, b, a)?;
                        (
                            t_code,
                            format!("Some({coerced_e})"),
                            RustTy::Optional(a.clone()),
                        )
                    }
                    (a, RustTy::Optional(b))
                        if !matches!(a, RustTy::Optional(_) | RustTy::NilUnknown) =>
                    {
                        let coerced_t = coerce_expr(t_code, a, b)?;
                        (
                            format!("Some({coerced_t})"),
                            e_code,
                            RustTy::Optional(b.clone()),
                        )
                    }
                    (RustTy::NilUnknown, other) => (
                        format!("{{ let _ = ({t_code}); None }}"),
                        format!("Some({e_code})"),
                        RustTy::Optional(Box::new(other.clone())),
                    ),
                    (other, RustTy::NilUnknown) => (
                        format!("Some({t_code})"),
                        format!("{{ let _ = ({e_code}); None }}"),
                        RustTy::Optional(Box::new(other.clone())),
                    ),
                    (t, _) => (t_code, e_code, t.clone()),
                };
                Ok((
                    format!("(if {cond} {{ {fc_t} }} else {{ {fc_e} }})"),
                    res_ty,
                ))
            }
            Expr::List(items) => {
                if items.is_empty() {
                    if let Some(RustTy::List(inner)) = expected {
                        let inner_str = inner.rust_type_str()?;
                        return Ok((
                            format!("Vec::<{inner_str}>::new()"),
                            RustTy::List(inner.clone()),
                        ));
                    }
                    return Ok(("Vec::new()".to_string(), RustTy::ListUnknown));
                }
                let item_hint = match expected {
                    Some(RustTy::List(inner)) => Some(inner.as_ref()),
                    _ => None,
                };
                let mut raw: Vec<(String, RustTy)> = Vec::with_capacity(items.len());
                let mut elem_ty: Option<RustTy> = item_hint.cloned();
                for item in items {
                    let (c, ty) = self.emit_expr_hint(item, true, item_hint)?;
                    elem_ty = match (elem_ty, &ty) {
                        (None, t) | (Some(RustTy::ListUnknown), t) => Some(t.clone()),
                        (Some(RustTy::NilUnknown), t) if *t != RustTy::NilUnknown => {
                            if matches!(t, RustTy::Optional(_)) {
                                Some(t.clone())
                            } else {
                                Some(RustTy::Optional(Box::new(t.clone())))
                            }
                        }
                        (Some(RustTy::Int), RustTy::Num) | (Some(RustTy::Num), RustTy::Int) => {
                            Some(RustTy::Num)
                        }
                        (cur, _) => cur,
                    };
                    raw.push((c, ty));
                }
                let inner = elem_ty.unwrap_or(RustTy::Num);
                let mut codes = Vec::with_capacity(raw.len());
                for (c, ty) in raw {
                    codes.push(coerce_expr(c, &ty, &inner)?);
                }
                Ok((
                    format!("vec![{}]", codes.join(", ")),
                    RustTy::List(Box::new(inner)),
                ))
            }
            Expr::Index {
                object,
                index,
                safe,
            } => {
                if *safe {
                    return Err(unsupported("safe_index"));
                }
                let (obj_code, obj_ty) = self.emit_expr(object, false)?;
                let elem_ty = match obj_ty {
                    RustTy::List(inner) => *inner,
                    _ => return Err(unsupported("index_non_list")),
                };
                let access = if elem_ty.is_copy() {
                    format!("({obj_code})[{index}]")
                } else {
                    format!("({obj_code})[{index}].clone()")
                };
                Ok((access, elem_ty))
            }
            Expr::Record { type_name, fields } => {
                let def = self
                    .records
                    .get(type_name)
                    .ok_or_else(|| unsupported(format!("unknown_record:{type_name}")))?
                    .clone();
                let field_tys: HashMap<&str, &RustTy> = def
                    .fields
                    .iter()
                    .map(|(fname, fty)| (fname.as_str(), fty))
                    .collect();
                let mut lets = String::new();
                let mut evaluated: HashMap<&str, String> = HashMap::new();
                for (fname, fexpr) in fields {
                    let fty = field_tys
                        .get(fname.as_str())
                        .ok_or_else(|| unsupported(format!("unknown_field:{type_name}.{fname}")))?;
                    let (vc, vt) = self.emit_expr_hint(fexpr, true, Some(fty))?;
                    let coerced = coerce_expr(vc, &vt, fty)?;
                    let tmp = self.fresh_tmp("rf");
                    let _ = write!(lets, "let {tmp} = {coerced}; ");
                    evaluated.insert(fname.as_str(), tmp);
                }
                let mut init_parts = Vec::with_capacity(def.fields.len());
                for (fname, _) in &def.fields {
                    let tmp = evaluated
                        .remove(fname.as_str())
                        .ok_or_else(|| unsupported(format!("missing_field:{type_name}.{fname}")))?;
                    init_parts.push(format!("{}: {tmp}", field_ident(fname)));
                }
                Ok((
                    format!(
                        "{{ {lets}{} {{ {} }} }}",
                        type_ident(type_name),
                        init_parts.join(", ")
                    ),
                    RustTy::Record(type_name.clone()),
                ))
            }
            Expr::Field {
                object,
                field,
                safe,
            } => {
                let (obj_code, obj_ty) = self.emit_expr(object, false)?;
                match (&obj_ty, *safe) {
                    (RustTy::Record(rname), false) => {
                        let def = self
                            .records
                            .get(rname)
                            .ok_or_else(|| unsupported(format!("unknown_record:{rname}")))?;
                        let (_, fty) =
                            def.fields.iter().find(|(f, _)| f == field).ok_or_else(|| {
                                unsupported(format!("unknown_field:{rname}.{field}"))
                            })?;
                        let fty = fty.clone();
                        let access = if owned && !fty.is_copy() {
                            format!("({obj_code}).{}.clone()", field_ident(field))
                        } else {
                            format!("({obj_code}).{}", field_ident(field))
                        };
                        Ok((access, fty))
                    }
                    (RustTy::Optional(inner), true) => {
                        let RustTy::Record(rname) = inner.as_ref() else {
                            return Err(unsupported("safe_field_non_record"));
                        };
                        let def = self
                            .records
                            .get(rname)
                            .ok_or_else(|| unsupported(format!("unknown_record:{rname}")))?;
                        let (_, fty) =
                            def.fields.iter().find(|(f, _)| f == field).ok_or_else(|| {
                                unsupported(format!("unknown_field:{rname}.{field}"))
                            })?;
                        let fty = fty.clone();
                        let map_body = if fty.is_copy() {
                            format!("__r.{}", field_ident(field))
                        } else {
                            format!("__r.{}.clone()", field_ident(field))
                        };
                        Ok((
                            format!("({obj_code}).as_ref().map(|__r| {map_body})"),
                            RustTy::Optional(Box::new(fty)),
                        ))
                    }
                    _ => Err(unsupported(format!("field_access:{obj_ty:?}.{field}"))),
                }
            }
            Expr::With { object, updates } => {
                let (obj_code, obj_ty) = self.emit_expr(object, true)?;
                let RustTy::Record(rname) = obj_ty else {
                    return Err(unsupported("with_non_record"));
                };
                let def = self
                    .records
                    .get(&rname)
                    .ok_or_else(|| unsupported(format!("unknown_record:{rname}")))?
                    .clone();
                let tmp = self.fresh_tmp("with");
                let mut block = format!("{{ let mut {tmp} = {obj_code}; ");
                for (fname, fexpr) in updates {
                    let (_, fty) =
                        def.fields.iter().find(|(f, _)| f == fname).ok_or_else(|| {
                            unsupported(format!("with_unknown_field:{rname}.{fname}"))
                        })?;
                    let (vc, vt) = self.emit_expr_hint(fexpr, true, Some(fty))?;
                    let coerced = coerce_expr(vc, &vt, fty)?;
                    let _ = write!(block, "{tmp}.{} = {coerced}; ", field_ident(fname));
                }
                let _ = write!(block, "{tmp} }}");
                Ok((block, RustTy::Record(rname)))
            }
            Expr::NilCoalesce { value, default } => {
                let (v_code, v_ty) = self.emit_expr(value, true)?;
                let inner_hint = match &v_ty {
                    RustTy::Optional(inner) => Some(inner.as_ref()),
                    _ => expected,
                };
                let (d_code, d_ty) = self.emit_expr_hint(default, true, inner_hint)?;
                match v_ty {
                    RustTy::Optional(inner) => {
                        let d_coerced = coerce_expr(d_code, &d_ty, &inner)?;
                        Ok((format!("({v_code}).unwrap_or_else(|| {d_coerced})"), *inner))
                    }
                    RustTy::NilUnknown => Ok((format!("{{ let _ = ({v_code}); {d_code} }}"), d_ty)),
                    _ => Err(unsupported("nil_coalesce_non_optional")),
                }
            }
            Expr::Ok(inner) => {
                let (ok_hint, err_ty) = match expected {
                    Some(RustTy::Result(ok, err)) => (Some((**ok).clone()), (**err).clone()),
                    _ => match &self.fn_ret {
                        RustTy::Result(ok, err) => (Some((**ok).clone()), (**err).clone()),
                        _ => (None, RustTy::Text),
                    },
                };
                let (ic, it) = self.emit_expr_hint(inner, true, ok_hint.as_ref())?;
                let ok_ty = ok_hint.unwrap_or_else(|| it.clone());
                let ic = coerce_expr(ic, &it, &ok_ty)?;
                Ok((
                    format!(
                        "Ok::<{}, {}>({ic})",
                        ok_ty.rust_type_str()?,
                        err_ty.rust_type_str()?
                    ),
                    RustTy::Result(Box::new(ok_ty), Box::new(err_ty)),
                ))
            }
            Expr::Err(inner) => {
                let (ok_ty, err_hint) = match expected {
                    Some(RustTy::Result(ok, err)) => ((**ok).clone(), Some((**err).clone())),
                    _ => match &self.fn_ret {
                        RustTy::Result(ok, err) => ((**ok).clone(), Some((**err).clone())),
                        _ => (RustTy::Num, None),
                    },
                };
                let (ic, it) = self.emit_expr_hint(inner, true, err_hint.as_ref())?;
                let err_ty = err_hint.unwrap_or_else(|| it.clone());
                let ic = coerce_expr(ic, &it, &err_ty)?;
                Ok((
                    format!(
                        "Err::<{}, {}>({ic})",
                        ok_ty.rust_type_str()?,
                        err_ty.rust_type_str()?
                    ),
                    RustTy::Result(Box::new(ok_ty), Box::new(err_ty)),
                ))
            }
            Expr::Match { subject, arms } => {
                let Some(subj) = subject else {
                    return Err(unsupported("match_expr_no_subject"));
                };
                self.emit_match_expr(subj, arms, expected)
            }
            Expr::Call {
                function,
                args,
                unwrap: UnwrapMode::PipePropagate,
            } if !args.is_empty() => {
                // PipePropagate evaluates ALL arguments in stored order first, then
                // unwraps the piped-in value (last arg) before calling the function,
                // leaving the call's return value untouched.
                let last_idx = args.len() - 1;
                let is_hof = matches!(function.as_str(), "map" | "flt" | "fld" | "flatmap");
                let user_sig = self.fn_sigs.get(function).cloned();
                let mut pre_lets = String::new();
                let mut patched_args: Vec<Expr> = Vec::with_capacity(args.len());
                self.scopes.push(HashMap::new());
                for (i, arg) in args[..last_idx].iter().enumerate() {
                    if is_hof && i == 0 {
                        patched_args.push(arg.clone());
                        continue;
                    }
                    let arg_hint = user_sig
                        .as_ref()
                        .and_then(|s| s.params.get(i).map(|(_, t)| t));
                    let (ac, at) = self.emit_expr_hint(arg, true, arg_hint)?;
                    let tmp_name = self.fresh_tmp("pa");
                    let _ = write!(pre_lets, "let {} = {ac}; ", var_ident(&tmp_name));
                    self.scopes.last_mut().unwrap().insert(tmp_name.clone(), at);
                    patched_args.push(Expr::Ref(tmp_name));
                }
                let (last_code, last_ty) = self.emit_expr(&args[last_idx], true)?;
                let (unwrapped_code, unwrapped_ty) =
                    self.apply_pipe_arg_unwrap(last_code, last_ty)?;
                let pipe_var = self.fresh_tmp("pipe");
                let _ = write!(
                    pre_lets,
                    "let {} = {unwrapped_code}; ",
                    var_ident(&pipe_var)
                );
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(pipe_var.clone(), unwrapped_ty);
                patched_args.push(Expr::Ref(pipe_var));
                let (call_code, call_ty) = self.emit_call(function, &patched_args, expected)?;
                self.scopes.pop();
                Ok((format!("{{ {pre_lets}{call_code} }}"), call_ty))
            }
            Expr::Call {
                function,
                args,
                unwrap,
            } => {
                let call_hint = match unwrap {
                    UnwrapMode::None | UnwrapMode::PipePropagate => expected,
                    _ => None,
                };
                let (call_code, call_ty) = self.emit_call(function, args, call_hint)?;
                self.apply_unwrap(call_code, call_ty, *unwrap)
            }
            Expr::Todo(msg) | Expr::Panic(msg) => {
                let (code, _) = self.emit_expr(msg, false)?;
                Ok((format!("panic!(\"{{}}\", {code})"), self.fn_ret.clone()))
            }
            Expr::AnonRecord { .. } => Err(unsupported("anon_record")),
            Expr::MakeClosure { .. } => Err(unsupported("standalone_closure_value")),
        }
    }

    fn apply_pipe_arg_unwrap(
        &self,
        code: String,
        ty: RustTy,
    ) -> Result<(String, RustTy), BackendError> {
        match ty {
            RustTy::Result(ok, err) => {
                if matches!(&self.fn_ret, RustTy::Result(_, fn_err) if **fn_err == *err) {
                    Ok((format!("(({code})?)"), *ok))
                } else {
                    Err(unsupported("propagate_result_in_non_result_fn"))
                }
            }
            RustTy::Optional(inner) => {
                if matches!(&self.fn_ret, RustTy::Optional(_)) {
                    Ok((format!("(({code})?)"), *inner))
                } else {
                    Err(unsupported("propagate_optional_in_non_optional_fn"))
                }
            }
            RustTy::NilUnknown => {
                if matches!(&self.fn_ret, RustTy::Optional(_)) {
                    Ok(("((Option::<f64>::None)?)".to_string(), RustTy::Num))
                } else {
                    Err(unsupported("propagate_optional_in_non_optional_fn"))
                }
            }
            other => Ok((code, other)),
        }
    }

    fn apply_unwrap(
        &self,
        code: String,
        ty: RustTy,
        unwrap: UnwrapMode,
    ) -> Result<(String, RustTy), BackendError> {
        match unwrap {
            UnwrapMode::None | UnwrapMode::PipePropagate => Ok((code, ty)),
            UnwrapMode::Propagate => match ty {
                RustTy::Result(ok, err) => {
                    if matches!(&self.fn_ret, RustTy::Result(_, fn_err) if **fn_err == *err) {
                        Ok((format!("(({code})?)"), *ok))
                    } else {
                        Err(unsupported("propagate_result_in_non_result_fn"))
                    }
                }
                RustTy::Optional(inner) => {
                    if matches!(&self.fn_ret, RustTy::Optional(_)) {
                        Ok((format!("(({code})?)"), *inner))
                    } else {
                        Err(unsupported("propagate_optional_in_non_optional_fn"))
                    }
                }
                _ => Err(unsupported("propagate_non_result_or_optional")),
            },
            UnwrapMode::Panic => match ty {
                RustTy::Result(ok, _) => Ok((
                    format!(
                        "({code}).unwrap_or_else(|__e| {{ eprintln!(\"runtime error[ILO-R010]: {{}}\", __e.ilo_fmt()); std::process::exit(1); }})"
                    ),
                    *ok,
                )),
                RustTy::Optional(inner) => Ok((
                    format!(
                        "({code}).unwrap_or_else(|| {{ eprintln!(\"runtime error[ILO-R010]: unwrapped nil\"); std::process::exit(1); }})"
                    ),
                    *inner,
                )),
                _ => Err(unsupported("panic_unwrap_non_result_or_optional")),
            },
        }
    }

    fn emit_match_expr(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        expected: Option<&RustTy>,
    ) -> Result<(String, RustTy), BackendError> {
        let (subj_code, subj_ty) = self.emit_expr(subject, true)?;
        let subj_var = self.fresh_tmp("me");
        let mut arm_results: Vec<(bool, String, String, String, RustTy)> =
            Vec::with_capacity(arms.len());
        let mut res_ty: Option<RustTy> = expected.cloned();

        for arm in arms {
            let mut bindings = Vec::new();
            let is_wild = matches!(arm.pattern, Pattern::Wildcard);
            let mut wild_prefix = String::new();
            let pat_str = if subj_ty == RustTy::Num {
                if is_wild {
                    bindings.push(("_".to_string(), RustTy::Num));
                    let _ = write!(wild_prefix, "let mut {} = {subj_var}; ", var_ident("_"));
                    "_".to_string()
                } else {
                    self.emit_float_pat_cond(&subj_var, &arm.pattern)?
                }
            } else if is_wild {
                bindings.push(("_".to_string(), subj_ty.clone()));
                if subj_ty == RustTy::Text {
                    let _ = write!(
                        wild_prefix,
                        "let mut {} = {subj_var}.clone(); ",
                        var_ident("_")
                    );
                    "_".to_string()
                } else {
                    format!("mut {}", var_ident("_"))
                }
            } else {
                self.emit_rust_pattern(&arm.pattern, &subj_ty, &mut bindings)?
            };
            self.scopes.push(HashMap::new());
            for (bn, bt) in bindings {
                self.scopes.last_mut().unwrap().insert(bn, bt);
            }
            let (raw_body_code, body_ty) = if arm.body.len() == 1
                && let Stmt::Expr(e) | Stmt::Return(e) = &arm.body[0].node
            {
                self.emit_expr_hint(e, true, res_ty.as_ref())?
            } else {
                // Multi-statement arm body inside match expression
                let acc = self.fresh_tmp("arm");
                let mut block = String::new();
                for s in &arm.body[..arm.body.len().saturating_sub(1)] {
                    block.push_str(&self.emit_stmt(&s.node, TailMode::Discard, 0)?);
                }
                let (tail_c, tail_t) = match arm.body.last().map(|s| &s.node) {
                    Some(Stmt::Expr(e)) | Some(Stmt::Return(e)) => {
                        self.emit_expr_hint(e, true, res_ty.as_ref())?
                    }
                    _ => return Err(unsupported("complex_match_expr_arm")),
                };
                let _ = write!(block, "let {acc} = {tail_c}; {acc}");
                (format!("{{ {block} }}"), tail_t)
            };
            self.scopes.pop();
            if res_ty.is_none() {
                res_ty = Some(body_ty.clone());
            }
            arm_results.push((is_wild, pat_str, wild_prefix, raw_body_code, body_ty));
        }

        let final_ty = res_ty.unwrap_or(RustTy::Num);
        let mut expr_str = String::new();
        if subj_ty == RustTy::Num {
            let _ = write!(expr_str, "{{ let {subj_var} = {subj_code}; ");
            let mut has_else = false;
            for (i, (is_wild, cond, wpref, bcode, bty)) in arm_results.into_iter().enumerate() {
                let bcode = coerce_expr(bcode, &bty, &final_ty)?;
                if is_wild {
                    has_else = true;
                    if i == 0 {
                        let _ = write!(expr_str, "{{ {wpref}{bcode} }}");
                    } else {
                        let _ = write!(expr_str, " else {{ {wpref}{bcode} }}");
                    }
                    break;
                } else {
                    let kw = if i == 0 { "if" } else { " else if" };
                    let _ = write!(expr_str, "{kw} {cond} {{ {wpref}{bcode} }}");
                }
            }
            if !has_else {
                let _ = write!(
                    expr_str,
                    " else {{ {} }}",
                    final_ty.default_expr(self.records)?
                );
            }
            expr_str.push_str(" }");
        } else {
            let head = if subj_ty == RustTy::Text {
                format!("{subj_var}.as_str()")
            } else {
                subj_var.clone()
            };
            let _ = write!(
                expr_str,
                "{{ let {subj_var} = {subj_code}; match {head} {{ "
            );
            let mut has_wild = false;
            let mut saw_ok = false;
            let mut saw_err = false;
            for (is_wild, pat, wpref, bcode, bty) in arm_results {
                if is_wild {
                    has_wild = true;
                } else if pat.starts_with("Ok(") {
                    saw_ok = true;
                } else if pat.starts_with("Err(") {
                    saw_err = true;
                }
                let bcode = coerce_expr(bcode, &bty, &final_ty)?;
                let _ = write!(expr_str, "{pat} => {{ {wpref}{bcode} }}, ");
            }
            if !has_wild && !(matches!(subj_ty, RustTy::Result(_, _)) && saw_ok && saw_err) {
                let _ = write!(
                    expr_str,
                    "_ => {{ {} }}, ",
                    final_ty.default_expr(self.records)?
                );
            }
            expr_str.push_str("} }");
        }
        Ok((expr_str, final_ty))
    }

    fn emit_numeric_pair(
        &mut self,
        left: &Expr,
        right: &Expr,
        prefer_int: bool,
    ) -> Result<(String, String, RustTy), BackendError> {
        let hint = if prefer_int { Some(&RustTy::Int) } else { None };
        let (l_code, l_ty) = self.emit_expr_hint(left, false, hint)?;
        let (r_code, r_ty) = self.emit_expr_hint(right, false, hint)?;
        match (&l_ty, &r_ty) {
            (RustTy::Int, RustTy::Int) => Ok((l_code, r_code, RustTy::Int)),
            (RustTy::Num, RustTy::Num) => Ok((l_code, r_code, RustTy::Num)),
            (RustTy::Int, RustTy::Num) => Ok((format!("(({l_code}) as f64)"), r_code, RustTy::Num)),
            (RustTy::Num, RustTy::Int) => Ok((l_code, format!("(({r_code}) as f64)"), RustTy::Num)),
            _ => Err(unsupported(format!("numeric_op:{l_ty:?}:{r_ty:?}"))),
        }
    }

    /// Check if either operand of a numeric op is already known `Int` so literals on
    /// the other side stay `i64` instead of forcing promotion to `f64`.
    fn expr_prefers_int(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Ref(n) => self.lookup_var(n) == Some(&RustTy::Int),
            Expr::Call { function, .. } => self
                .fn_sigs
                .get(function)
                .is_some_and(|s| s.ret == RustTy::Int),
            Expr::UnaryOp {
                op: UnaryOp::Negate,
                operand,
            } => self.expr_prefers_int(operand),
            Expr::BinOp {
                op: BinOp::Add | BinOp::Subtract | BinOp::Multiply | BinOp::FloorDiv,
                left,
                right,
            } => self.expr_prefers_int(left) || self.expr_prefers_int(right),
            Expr::Ternary {
                then_expr,
                else_expr,
                ..
            } => self.expr_prefers_int(then_expr) || self.expr_prefers_int(else_expr),
            _ => false,
        }
    }

    fn emit_binop(
        &mut self,
        op: &BinOp,
        left: &Expr,
        right: &Expr,
        expected: Option<&RustTy>,
    ) -> Result<(String, RustTy), BackendError> {
        let prefer_int = matches!(expected, Some(RustTy::Int))
            || self.expr_prefers_int(left)
            || self.expr_prefers_int(right);

        match op {
            BinOp::And => {
                let l = self.emit_bool_cond(left, false)?;
                let r = self.emit_bool_cond(right, false)?;
                Ok((format!("(({l}) && ({r}))"), RustTy::Bool))
            }
            BinOp::Or => {
                let l = self.emit_bool_cond(left, false)?;
                let r = self.emit_bool_cond(right, false)?;
                Ok((format!("(({l}) || ({r}))"), RustTy::Bool))
            }
            BinOp::Append => {
                let (l_code, l_ty) = self.emit_expr(left, true)?;
                let item_hint = match &l_ty {
                    RustTy::List(inner) => Some(inner.as_ref()),
                    _ => None,
                };
                let (r_code, r_ty) = self.emit_expr_hint(right, true, item_hint)?;
                let (res_ty, item) = match l_ty {
                    RustTy::List(inner) => {
                        let c = coerce_expr(r_code, &r_ty, &inner)?;
                        (RustTy::List(inner), c)
                    }
                    RustTy::ListUnknown => (RustTy::List(Box::new(r_ty)), r_code),
                    _ => return Err(unsupported("append_non_list")),
                };
                Ok((
                    format!("{{ let mut __v = {l_code}; __v.push({item}); __v }}"),
                    res_ty,
                ))
            }
            BinOp::Add => {
                let hint = if prefer_int { Some(&RustTy::Int) } else { None };
                let (l_code, l_ty) = self.emit_expr_hint(left, false, hint)?;
                let (r_code, r_ty) = self.emit_expr_hint(right, false, hint)?;
                match (&l_ty, &r_ty) {
                    (RustTy::Int, RustTy::Int) => {
                        Ok((format!("(({l_code}) + ({r_code}))"), RustTy::Int))
                    }
                    (RustTy::Num, RustTy::Num) => {
                        Ok((format!("(({l_code}) + ({r_code}))"), RustTy::Num))
                    }
                    (RustTy::Int, RustTy::Num) => {
                        Ok((format!("((({l_code}) as f64) + ({r_code}))"), RustTy::Num))
                    }
                    (RustTy::Num, RustTy::Int) => {
                        Ok((format!("(({l_code}) + (({r_code}) as f64))"), RustTy::Num))
                    }
                    (RustTy::Text, RustTy::Text) => Ok((
                        format!("format!(\"{{}}{{}}\", {l_code}, {r_code})"),
                        RustTy::Text,
                    )),
                    _ => Err(unsupported(format!("add:{l_ty:?}:{r_ty:?}"))),
                }
            }
            BinOp::Subtract => {
                let (l, r, ty) = self.emit_numeric_pair(left, right, prefer_int)?;
                Ok((format!("(({l}) - ({r}))"), ty))
            }
            BinOp::Multiply => {
                let (l, r, ty) = self.emit_numeric_pair(left, right, prefer_int)?;
                Ok((format!("(({l}) * ({r}))"), ty))
            }
            BinOp::Divide => {
                let l = self.emit_f64_arg(left)?;
                let r = self.emit_f64_arg(right)?;
                if matches!(right, Expr::Literal(Literal::Number(c)) if *c != 0.0 && c.is_finite())
                {
                    Ok((format!("(({l}) / ({r}))"), RustTy::Num))
                } else {
                    Ok((format!("__ilo_div({l}, {r})"), RustTy::Num))
                }
            }
            BinOp::FloorDiv => {
                let (l, r, ty) = self.emit_numeric_pair(left, right, prefer_int)?;
                if ty == RustTy::Int {
                    if let Expr::Literal(Literal::Number(c)) = right
                        && let Some(ci) = int_spec::exact_int_lit(*c)
                        && ci > 0
                    {
                        return Ok((format!("(({l}).div_euclid({ci}_i64))"), RustTy::Int));
                    }
                    Ok((format!("__ilo_ifdiv({l}, {r})"), RustTy::Int))
                } else if matches!(right, Expr::Literal(Literal::Number(c)) if *c != 0.0 && c.is_finite())
                {
                    Ok((format!("(({l}) / ({r})).floor()"), RustTy::Num))
                } else {
                    Ok((format!("__ilo_fdiv({l}, {r})"), RustTy::Num))
                }
            }
            BinOp::Equals | BinOp::NotEquals => {
                let hint = if prefer_int { Some(&RustTy::Int) } else { None };
                let (l_code, l_ty) = self.emit_expr_hint(left, false, hint)?;
                let (r_code, r_ty) = self.emit_expr_hint(right, false, hint)?;
                let sym = if matches!(op, BinOp::Equals) {
                    "=="
                } else {
                    "!="
                };
                match (&l_ty, &r_ty) {
                    (RustTy::Int, RustTy::Num) => {
                        return Ok((
                            format!("((({l_code}) as f64) {sym} ({r_code}))"),
                            RustTy::Bool,
                        ));
                    }
                    (RustTy::Num, RustTy::Int) => {
                        return Ok((
                            format!("(({l_code}) {sym} (({r_code}) as f64))"),
                            RustTy::Bool,
                        ));
                    }
                    (RustTy::Optional(_), RustTy::NilUnknown) => {
                        return Ok((
                            if sym == "==" {
                                format!("({l_code}).is_none()")
                            } else {
                                format!("({l_code}).is_some()")
                            },
                            RustTy::Bool,
                        ));
                    }
                    (RustTy::NilUnknown, RustTy::Optional(_)) => {
                        return Ok((
                            if sym == "==" {
                                format!("({r_code}).is_none()")
                            } else {
                                format!("({r_code}).is_some()")
                            },
                            RustTy::Bool,
                        ));
                    }
                    _ => {}
                }
                let compatible = l_ty == r_ty
                    || matches!(
                        (&l_ty, &r_ty),
                        (RustTy::List(_), RustTy::ListUnknown)
                            | (RustTy::ListUnknown, RustTy::List(_))
                    );
                if !compatible {
                    return Err(unsupported(format!("cmp:{l_ty:?}:{r_ty:?}")));
                }
                Ok((format!("(({l_code}) {sym} ({r_code}))"), RustTy::Bool))
            }
            BinOp::GreaterThan | BinOp::LessThan | BinOp::GreaterOrEqual | BinOp::LessOrEqual => {
                let sym = match op {
                    BinOp::GreaterThan => ">",
                    BinOp::LessThan => "<",
                    BinOp::GreaterOrEqual => ">=",
                    BinOp::LessOrEqual => "<=",
                    _ => unreachable!(),
                };
                let hint = if prefer_int { Some(&RustTy::Int) } else { None };
                let (l_code, l_ty) = self.emit_expr_hint(left, false, hint)?;
                let (r_code, r_ty) = self.emit_expr_hint(right, false, hint)?;
                match (&l_ty, &r_ty) {
                    (RustTy::Int, RustTy::Int)
                    | (RustTy::Num, RustTy::Num)
                    | (RustTy::Text, RustTy::Text) => {
                        Ok((format!("(({l_code}) {sym} ({r_code}))"), RustTy::Bool))
                    }
                    (RustTy::Int, RustTy::Num) => Ok((
                        format!("((({l_code}) as f64) {sym} ({r_code}))"),
                        RustTy::Bool,
                    )),
                    (RustTy::Num, RustTy::Int) => Ok((
                        format!("(({l_code}) {sym} (({r_code}) as f64))"),
                        RustTy::Bool,
                    )),
                    _ => Err(unsupported(format!("ord:{l_ty:?}:{r_ty:?}"))),
                }
            }
        }
    }

    fn hof_needs_item_types(&self, fn_arg: &Expr, item_arity: usize) -> bool {
        let fname = match fn_arg {
            Expr::Ref(n) => n.as_str(),
            Expr::MakeClosure { fn_name, .. } => fn_name.as_str(),
            _ => return false,
        };
        self.lambda_decls
            .get(fname)
            .is_some_and(|ld| ld.params.iter().take(item_arity).any(|p| p.ty == Type::Any))
    }

    /// Resolve a HOF callback (`Expr::Ref(fn_name)` or `Expr::MakeClosure { fn_name, captures }`)
    /// into `(callee_rust_ident, callee_sig, pre_capture_lets, extra_capture_args)`.
    fn resolve_hof_callback(
        &mut self,
        fn_arg: &Expr,
        item_arity: usize,
        item_types: &[Option<RustTy>],
    ) -> Result<(String, FnSig, String, Vec<String>), BackendError> {
        let (fname, captures): (&str, &[Expr]) = match fn_arg {
            Expr::Ref(n) => (n.as_str(), &[]),
            Expr::MakeClosure { fn_name, captures } => (fn_name.as_str(), captures.as_slice()),
            _ => return Err(unsupported("hof_dynamic_callback")),
        };

        // Monomorphize lifted lambda (`__lit_N`) using concrete item + capture types.
        if let Some(ld) = self.lambda_decls.get(fname) {
            if ld.params.len() != item_arity + captures.len() {
                return Err(unsupported(format!(
                    "hof_arity_mismatch:{fname}:{}:{}",
                    ld.params.len(),
                    item_arity + captures.len()
                )));
            }
            if ld.uses_io && !self.uses_io {
                return Err(unsupported(format!("hof_io_in_pure_fn:{fname}")));
            }
            let mut r_params = Vec::with_capacity(ld.params.len());
            for (i, p) in ld.params[..item_arity].iter().enumerate() {
                let pty = if p.ty == Type::Any {
                    item_types
                        .get(i)
                        .and_then(|t| t.clone())
                        .ok_or_else(|| unsupported(format!("hof_untyped_param:{fname}")))?
                } else {
                    RustTy::from_ast(&p.ty, self.record_names)?
                };
                r_params.push((p.name.clone(), pty));
            }
            let mut lets = String::new();
            let mut cap_args = Vec::with_capacity(captures.len());
            for (i, cap_expr) in captures.iter().enumerate() {
                let p = &ld.params[item_arity + i];
                let (cc, ct) = self.emit_expr(cap_expr, true)?;
                let concrete_ty = if p.ty == Type::Any {
                    ct.clone()
                } else {
                    RustTy::from_ast(&p.ty, self.record_names)?
                };
                let coerced = coerce_expr(cc, &ct, &concrete_ty)?;
                let tmp = self.fresh_tmp("cap");
                let ty_str = concrete_ty.rust_type_str()?;
                let _ = write!(lets, "let {tmp}: {ty_str} = {coerced}; ");
                if concrete_ty.is_copy() {
                    cap_args.push(tmp);
                } else {
                    cap_args.push(format!("{tmp}.clone()"));
                }
                r_params.push((p.name.clone(), concrete_ty));
            }
            let empty_ints: HashSet<String> = HashSet::new();
            let (ret_ty, body_code) = if *ld.return_type == Type::Any {
                let Some((last_stmt, prefix)) = ld.body.split_last() else {
                    return Err(unsupported(format!("hof_empty_untyped_lambda:{fname}")));
                };
                if body_has_return(prefix) {
                    return Err(unsupported(format!(
                        "hof_untyped_lambda_early_return:{fname}"
                    )));
                }
                let tail_expr = match &last_stmt.node {
                    Stmt::Expr(e) | Stmt::Return(e) => e,
                    _ => return Err(unsupported(format!("hof_untyped_lambda_tail:{fname}"))),
                };
                let mut sub = FnEmitter {
                    fn_sigs: self.fn_sigs,
                    lambda_decls: self.lambda_decls,
                    records: self.records,
                    record_names: self.record_names,
                    io_fns: self.io_fns,
                    int_locals: &empty_ints,
                    program_uses_atan2: self.program_uses_atan2,
                    fn_ret: RustTy::Num,
                    uses_io: ld.uses_io,
                    scopes: vec![HashMap::new()],
                    tmp_counter: 0,
                };
                for (pname, pty) in &r_params {
                    sub.scopes[0].insert(pname.clone(), pty.clone());
                }
                let prefix_code = if prefix.is_empty() {
                    String::new()
                } else {
                    sub.emit_stmts(prefix, TailMode::Discard, 0)?
                };
                let (tail_code, tail_ty) = sub.emit_expr(tail_expr, true)?;
                if matches!(
                    tail_ty,
                    RustTy::ListUnknown | RustTy::NilUnknown | RustTy::MapUnknown
                ) {
                    return Err(unsupported(format!("hof_untyped_lambda_return:{fname}")));
                }
                let body = if prefix_code.is_empty() {
                    format!("return {tail_code};")
                } else {
                    format!("{prefix_code}\nreturn {tail_code};")
                };
                (tail_ty, body)
            } else {
                let ret_ty = RustTy::from_ast(ld.return_type, self.record_names)?;
                let mut sub = FnEmitter {
                    fn_sigs: self.fn_sigs,
                    lambda_decls: self.lambda_decls,
                    records: self.records,
                    record_names: self.record_names,
                    io_fns: self.io_fns,
                    int_locals: &empty_ints,
                    program_uses_atan2: self.program_uses_atan2,
                    fn_ret: ret_ty.clone(),
                    uses_io: ld.uses_io,
                    scopes: vec![HashMap::new()],
                    tmp_counter: 0,
                };
                for (pname, pty) in &r_params {
                    sub.scopes[0].insert(pname.clone(), pty.clone());
                }
                let body = sub.emit_stmts(ld.body, TailMode::Return, 0)?;
                (ret_ty, body)
            };
            let local_fn = self.fresh_tmp("lam");
            let mut param_strs = Vec::new();
            if ld.uses_io {
                param_strs.push("__ilo_out: &mut __IloOut<'_>".to_string());
            }
            for (pname, pty) in &r_params {
                param_strs.push(format!(
                    "mut {}: {}",
                    var_ident(pname),
                    pty.rust_type_str()?
                ));
            }
            let _ = write!(
                lets,
                "fn {local_fn}({}) -> {} {{ {body_code} }} ",
                param_strs.join(", "),
                ret_ty.rust_type_str()?
            );
            let sig = FnSig {
                params: r_params,
                ret: ret_ty,
                uses_io: ld.uses_io,
            };
            return Ok((local_fn, sig, lets, cap_args));
        }

        let sig = self
            .fn_sigs
            .get(fname)
            .cloned()
            .ok_or_else(|| unsupported(format!("hof_unknown_fn:{fname}")))?;
        if sig.params.len() != item_arity + captures.len() {
            return Err(unsupported(format!(
                "hof_arity_mismatch:{fname}:{}:{}",
                sig.params.len(),
                item_arity + captures.len()
            )));
        }
        if sig.uses_io && !self.uses_io {
            return Err(unsupported(format!("hof_io_in_pure_fn:{fname}")));
        }
        let mut lets = String::new();
        let mut cap_args = Vec::with_capacity(captures.len());
        for (i, cap_expr) in captures.iter().enumerate() {
            let (_, pty) = &sig.params[item_arity + i];
            let (cc, ct) = self.emit_expr_hint(cap_expr, !pty.is_copy(), Some(pty))?;
            let coerced = coerce_expr(cc, &ct, pty)?;
            let tmp = self.fresh_tmp("cap");
            let ty_str = pty.rust_type_str()?;
            let _ = write!(lets, "let {tmp}: {ty_str} = {coerced}; ");
            if pty.is_copy() {
                cap_args.push(tmp);
            } else {
                cap_args.push(format!("{tmp}.clone()"));
            }
        }
        Ok((fn_ident(fname), sig, lets, cap_args))
    }

    fn emit_f64_arg(&mut self, expr: &Expr) -> Result<String, BackendError> {
        let (c, ty) = self.emit_expr(expr, false)?;
        match ty {
            RustTy::Num => Ok(c),
            RustTy::Int => Ok(format!("(({c}) as f64)")),
            _ => Err(unsupported(format!("expected_num:{ty:?}"))),
        }
    }

    fn emit_call(
        &mut self,
        function: &str,
        args: &[Expr],
        expected: Option<&RustTy>,
    ) -> Result<(String, RustTy), BackendError> {
        // A 0-arg call whose name matches a local binding in scope (e.g. `^e: ^e`
        // shadowing the `e` math constant) refers to the local variable.
        if args.is_empty()
            && let Some(ty) = self.lookup_var(function).cloned()
        {
            let ident = var_ident(function);
            return if ty.is_copy() {
                Ok((ident, ty))
            } else {
                Ok((format!("{ident}.clone()"), ty))
            };
        }

        // User-defined function call
        if let Some(sig) = self.fn_sigs.get(function).cloned() {
            if args.len() != sig.params.len() {
                return Err(unsupported(format!(
                    "arity_mismatch:{function}:{}:{}",
                    args.len(),
                    sig.params.len()
                )));
            }
            if sig.uses_io {
                if !self.uses_io {
                    return Err(unsupported(format!("io_call_in_pure_fn:{function}")));
                }
                let mut lets = String::new();
                let mut call_args = vec!["__ilo_out".to_string()];
                for (arg, (_, pty)) in args.iter().zip(sig.params.iter()) {
                    let (code, ty) = self.emit_expr_hint(arg, !pty.is_copy(), Some(pty))?;
                    let coerced = coerce_expr(code, &ty, pty)?;
                    let tmp = self.fresh_tmp("arg");
                    let ty_str = pty.rust_type_str()?;
                    let _ = write!(lets, "let {tmp}: {ty_str} = {coerced}; ");
                    call_args.push(tmp);
                }
                return Ok((
                    format!(
                        "{{ {lets}{}({}) }}",
                        fn_ident(function),
                        call_args.join(", ")
                    ),
                    sig.ret,
                ));
            }
            let mut emitted_args = Vec::with_capacity(args.len());
            for (arg, (_, pty)) in args.iter().zip(sig.params.iter()) {
                let (code, ty) = self.emit_expr_hint(arg, !pty.is_copy(), Some(pty))?;
                let coerced = coerce_expr(code, &ty, pty)?;
                emitted_args.push(coerced);
            }
            return Ok((
                format!("{}({})", fn_ident(function), emitted_args.join(", ")),
                sig.ret,
            ));
        }

        // Builtin dispatch
        match (function, args.len()) {
            ("pi", 0) => Ok(("std::f64::consts::PI".to_string(), RustTy::Num)),
            ("tau", 0) => Ok(("std::f64::consts::TAU".to_string(), RustTy::Num)),
            ("e", 0) => Ok(("std::f64::consts::E".to_string(), RustTy::Num)),
            ("abs", 1) => {
                let pref = matches!(expected, Some(RustTy::Int)) || self.expr_prefers_int(&args[0]);
                let (a, ty) = self.emit_expr_hint(
                    &args[0],
                    false,
                    if pref { Some(&RustTy::Int) } else { None },
                )?;
                match ty {
                    RustTy::Int => Ok((format!("({a}).abs()"), RustTy::Int)),
                    RustTy::Num => Ok((format!("({a}).abs()"), RustTy::Num)),
                    _ => Err(unsupported("abs_non_num")),
                }
            }
            ("neg", 1) => {
                let pref = matches!(expected, Some(RustTy::Int)) || self.expr_prefers_int(&args[0]);
                let (a, ty) = self.emit_expr_hint(
                    &args[0],
                    false,
                    if pref { Some(&RustTy::Int) } else { None },
                )?;
                match ty {
                    RustTy::Int => Ok((format!("(-({a}))"), RustTy::Int)),
                    RustTy::Num => Ok((format!("(-({a}))"), RustTy::Num)),
                    _ => Err(unsupported("neg_non_num")),
                }
            }
            ("flr", 1) => {
                let pref = matches!(expected, Some(RustTy::Int)) || self.expr_prefers_int(&args[0]);
                let (a, ty) = self.emit_expr_hint(
                    &args[0],
                    false,
                    if pref { Some(&RustTy::Int) } else { None },
                )?;
                match ty {
                    RustTy::Int => Ok((a, RustTy::Int)),
                    RustTy::Num => Ok((format!("({a}).floor()"), RustTy::Num)),
                    _ => Err(unsupported("flr_non_num")),
                }
            }
            ("cel", 1) => {
                let pref = matches!(expected, Some(RustTy::Int)) || self.expr_prefers_int(&args[0]);
                let (a, ty) = self.emit_expr_hint(
                    &args[0],
                    false,
                    if pref { Some(&RustTy::Int) } else { None },
                )?;
                match ty {
                    RustTy::Int => Ok((a, RustTy::Int)),
                    RustTy::Num => Ok((format!("({a}).ceil()"), RustTy::Num)),
                    _ => Err(unsupported("cel_non_num")),
                }
            }
            ("rou", 1) => {
                let pref = matches!(expected, Some(RustTy::Int)) || self.expr_prefers_int(&args[0]);
                let (a, ty) = self.emit_expr_hint(
                    &args[0],
                    false,
                    if pref { Some(&RustTy::Int) } else { None },
                )?;
                match ty {
                    RustTy::Int => Ok((a, RustTy::Int)),
                    RustTy::Num => Ok((format!("({a}).round()"), RustTy::Num)),
                    _ => Err(unsupported("rou_non_num")),
                }
            }
            ("sqrt", 1) => Ok((
                format!("({}).sqrt()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("log", 1) => Ok((
                format!("({}).ln()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("log10", 1) => Ok((
                format!("({}).log10()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("log2", 1) => Ok((
                format!("({}).log2()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("exp", 1) => Ok((
                format!("({}).exp()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("sin", 1) => Ok((
                format!("({}).sin()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("cos", 1) => Ok((
                format!("({}).cos()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("tan", 1) => Ok((
                format!("({}).tan()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("asin", 1) => Ok((
                format!("({}).asin()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("acos", 1) => Ok((
                format!("({}).acos()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("atan", 1) => Ok((
                format!("({}).atan()", self.emit_f64_arg(&args[0])?),
                RustTy::Num,
            )),
            ("atan2", 2) => {
                let y = self.emit_f64_arg(&args[0])?;
                let x = self.emit_f64_arg(&args[1])?;
                Ok((format!("({y}).atan2({x})"), RustTy::Num))
            }
            ("pow", 2) => {
                let a = self.emit_f64_arg(&args[0])?;
                let b = self.emit_f64_arg(&args[1])?;
                Ok((format!("({a}).powf({b})"), RustTy::Num))
            }
            ("mod", 2) => {
                if self.program_uses_atan2 {
                    let a = self.emit_f64_arg(&args[0])?;
                    let b = self.emit_f64_arg(&args[1])?;
                    return Ok((format!("__ilo_mod({a}, {b})"), RustTy::Num));
                }
                let pref = matches!(expected, Some(RustTy::Int))
                    || self.expr_prefers_int(&args[0])
                    || self.expr_prefers_int(&args[1]);
                let (a, b, ty) = self.emit_numeric_pair(&args[0], &args[1], pref)?;
                if ty == RustTy::Int {
                    if let Expr::Literal(Literal::Number(c)) = &args[1]
                        && let Some(ci) = int_spec::exact_int_lit(*c)
                        && ci != 0
                    {
                        return Ok((format!("(({a}) % ({ci}_i64))"), RustTy::Int));
                    }
                    Ok((format!("__ilo_imod({a}, {b})"), RustTy::Int))
                } else {
                    Ok((format!("__ilo_mod({a}, {b})"), RustTy::Num))
                }
            }
            ("min", 2) => {
                let pref = matches!(expected, Some(RustTy::Int))
                    || self.expr_prefers_int(&args[0])
                    || self.expr_prefers_int(&args[1]);
                let (a, b, ty) = self.emit_numeric_pair(&args[0], &args[1], pref)?;
                Ok((format!("({a}).min({b})"), ty))
            }
            ("max", 2) => {
                let pref = matches!(expected, Some(RustTy::Int))
                    || self.expr_prefers_int(&args[0])
                    || self.expr_prefers_int(&args[1]);
                let (a, b, ty) = self.emit_numeric_pair(&args[0], &args[1], pref)?;
                Ok((format!("({a}).max({b})"), ty))
            }
            ("clamp", 3) => {
                let pref = matches!(expected, Some(RustTy::Int))
                    || self.expr_prefers_int(&args[0])
                    || self.expr_prefers_int(&args[1])
                    || self.expr_prefers_int(&args[2]);
                let hint = if pref { Some(&RustTy::Int) } else { None };
                let (x, xt) = self.emit_expr_hint(&args[0], false, hint)?;
                let (lo, lot) = self.emit_expr_hint(&args[1], false, hint)?;
                let (hi, hit) = self.emit_expr_hint(&args[2], false, hint)?;
                if xt == RustTy::Int && lot == RustTy::Int && hit == RustTy::Int {
                    Ok((format!("__ilo_iclamp({x}, {lo}, {hi})"), RustTy::Int))
                } else if xt.is_numeric() && lot.is_numeric() && hit.is_numeric() {
                    let xf = coerce_expr(x, &xt, &RustTy::Num)?;
                    let lof = coerce_expr(lo, &lot, &RustTy::Num)?;
                    let hif = coerce_expr(hi, &hit, &RustTy::Num)?;
                    Ok((format!("__ilo_clamp({xf}, {lof}, {hif})"), RustTy::Num))
                } else {
                    Err(unsupported("clamp_non_num"))
                }
            }
            ("within", 3) => {
                let pref = self.expr_prefers_int(&args[0])
                    || self.expr_prefers_int(&args[1])
                    || self.expr_prefers_int(&args[2]);
                let hint = if pref { Some(&RustTy::Int) } else { None };
                let (v, vt) = self.emit_expr_hint(&args[0], false, hint)?;
                let (lo, lot) = self.emit_expr_hint(&args[1], false, hint)?;
                let (hi, hit) = self.emit_expr_hint(&args[2], false, hint)?;
                let (vc, loc, hic) =
                    if vt == RustTy::Int && lot == RustTy::Int && hit == RustTy::Int {
                        (v, lo, hi)
                    } else if vt.is_numeric() && lot.is_numeric() && hit.is_numeric() {
                        (
                            coerce_expr(v, &vt, &RustTy::Num)?,
                            coerce_expr(lo, &lot, &RustTy::Num)?,
                            coerce_expr(hi, &hit, &RustTy::Num)?,
                        )
                    } else {
                        return Err(unsupported("within_non_num"));
                    };
                Ok((
                    format!(
                        "{{ let __w = ({vc}); let __lo = ({loc}); let __hi = ({hic}); __w >= __lo && __w <= __hi }}"
                    ),
                    RustTy::Bool,
                ))
            }
            ("len", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                match ty {
                    RustTy::List(_) | RustTy::Map(_, _) => {
                        Ok((format!("(({a}).len() as f64)"), RustTy::Num))
                    }
                    RustTy::ListUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("(({a}).len() as f64)"), RustTy::Num))
                        } else {
                            Ok((
                                format!("{{ let __l: Vec<f64> = ({a}); __l.len() as f64 }}"),
                                RustTy::Num,
                            ))
                        }
                    }
                    RustTy::MapUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("(({a}).len() as f64)"), RustTy::Num))
                        } else {
                            Ok((
                                format!(
                                    "{{ let __m: std::collections::BTreeMap<String, f64> = ({a}); __m.len() as f64 }}"
                                ),
                                RustTy::Num,
                            ))
                        }
                    }
                    RustTy::Text => Ok((format!("(({a}).chars().count() as f64)"), RustTy::Num)),
                    _ => Err(unsupported("len_non_collection")),
                }
            }
            ("sum", 1) => {
                let num_list = RustTy::List(Box::new(RustTy::Num));
                let (a, ty) = self.emit_expr_hint(&args[0], false, Some(&num_list))?;
                match ty {
                    RustTy::List(inner) if *inner == RustTy::Num => {
                        Ok((format!("({a}).iter().copied().sum::<f64>()"), RustTy::Num))
                    }
                    RustTy::List(inner) if *inner == RustTy::Int => Ok((
                        format!("(({a}).iter().copied().sum::<i64>() as f64)"),
                        RustTy::Num,
                    )),
                    RustTy::ListUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("__ilo_sum_f64(&({a}))"), RustTy::Num))
                        } else {
                            Ok((
                                format!(
                                    "{{ let __s: Vec<f64> = ({a}); __s.iter().copied().sum::<f64>() }}"
                                ),
                                RustTy::Num,
                            ))
                        }
                    }
                    _ => Err(unsupported("sum_non_num_list")),
                }
            }
            ("prod", 1) => {
                let num_list = RustTy::List(Box::new(RustTy::Num));
                let (a, ty) = self.emit_expr_hint(&args[0], false, Some(&num_list))?;
                match ty {
                    RustTy::List(inner) if *inner == RustTy::Num => Ok((
                        format!("({a}).iter().copied().product::<f64>()"),
                        RustTy::Num,
                    )),
                    RustTy::List(inner) if *inner == RustTy::Int => Ok((
                        format!("({a}).iter().map(|&__x| __x as f64).product::<f64>()"),
                        RustTy::Num,
                    )),
                    _ => Err(unsupported("prod_non_num_list")),
                }
            }
            ("avg", 1) => {
                let num_list = RustTy::List(Box::new(RustTy::Num));
                let (a, ty) = self.emit_expr_hint(&args[0], false, Some(&num_list))?;
                match ty {
                    RustTy::List(inner) if *inner == RustTy::Num => {
                        Ok((format!("__ilo_avg_f64(&({a}))"), RustTy::Num))
                    }
                    RustTy::List(inner) if *inner == RustTy::Int => {
                        Ok((format!("__ilo_avg_i64(&({a}))"), RustTy::Num))
                    }
                    RustTy::ListUnknown => Ok((
                        format!("{{ let __xs: Vec<f64> = ({a}); __ilo_avg_f64(&__xs) }}"),
                        RustTy::Num,
                    )),
                    _ => Err(unsupported("avg_non_num_list")),
                }
            }
            // ── Map builtins ──
            ("mmap", 0) => {
                if let Some(RustTy::Map(k, v)) = expected {
                    Ok((
                        format!(
                            "std::collections::BTreeMap::<{}, {}>::new()",
                            k.rust_type_str()?,
                            v.rust_type_str()?
                        ),
                        RustTy::Map(k.clone(), v.clone()),
                    ))
                } else {
                    Ok((
                        "std::collections::BTreeMap::new()".to_string(),
                        RustTy::MapUnknown,
                    ))
                }
            }
            ("mget", 2) => {
                let (m, mty) = self.emit_expr(&args[0], false)?;
                let (k, kty) = self.emit_expr(&args[1], false)?;
                match mty {
                    RustTy::Map(ek, ev) => {
                        let kc = coerce_expr(k, &kty, &ek)?;
                        Ok((format!("({m}).get(&({kc})).cloned()"), RustTy::Optional(ev)))
                    }
                    RustTy::MapUnknown => {
                        // An empty `mmap` always misses; avoid pinning a local `MapUnknown`
                        // variable's value type here so a subsequent `mset m k v` with any
                        // value type (e.g. String) still compiles cleanly.
                        let (opt_ty, none_expr) = match expected {
                            Some(t @ RustTy::Optional(inner)) => (
                                t.clone(),
                                format!("Option::<{}>::None", inner.rust_type_str()?),
                            ),
                            _ => (RustTy::NilUnknown, "Option::<f64>::None".to_string()),
                        };
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("{{ let _ = ({k}); {none_expr} }}"), opt_ty))
                        } else {
                            Ok((
                                format!(
                                    "{{ let _: std::collections::BTreeMap<String, f64> = ({m}); let _ = ({k}); {none_expr} }}"
                                ),
                                opt_ty,
                            ))
                        }
                    }
                    _ => Err(unsupported("mget_non_map")),
                }
            }
            ("mget-or", 3) => {
                let (m, mty) = self.emit_expr(&args[0], false)?;
                let (k, kty) = self.emit_expr(&args[1], true)?;
                match mty {
                    RustTy::Map(ek, ev) => {
                        let kc = coerce_expr(k, &kty, &ek)?;
                        let (d, dt) = self.emit_expr_hint(&args[2], true, Some(&ev))?;
                        let dc = coerce_expr(d, &dt, &ev)?;
                        let m_tmp = self.fresh_tmp("m");
                        let k_tmp = self.fresh_tmp("k");
                        let d_tmp = self.fresh_tmp("def");
                        Ok((
                            format!(
                                "{{ let {m_tmp} = &({m}); let {k_tmp} = {kc}; let {d_tmp} = {dc}; {m_tmp}.get(&{k_tmp}).cloned().unwrap_or({d_tmp}) }}"
                            ),
                            *ev,
                        ))
                    }
                    RustTy::MapUnknown => {
                        if !kty.is_ord_map_key() {
                            return Err(unsupported(format!("map_key:{kty:?}")));
                        }
                        let (d, dt) = self.emit_expr(&args[2], true)?;
                        let m_tmp = self.fresh_tmp("m");
                        let k_tmp = self.fresh_tmp("k");
                        let d_tmp = self.fresh_tmp("def");
                        if let Expr::Ref(mname) = &args[0] {
                            let k_str = kty.rust_type_str()?;
                            if !matches!(
                                dt,
                                RustTy::ListUnknown | RustTy::NilUnknown | RustTy::MapUnknown
                            ) {
                                let learned =
                                    RustTy::Map(Box::new(kty.clone()), Box::new(dt.clone()));
                                for sc in self.scopes.iter_mut().rev() {
                                    if let Some(slot) = sc.get_mut(mname) {
                                        if *slot == RustTy::MapUnknown {
                                            *slot = learned;
                                        }
                                        break;
                                    }
                                }
                            }
                            Ok((
                                format!(
                                    "{{ let {m_tmp}: &std::collections::BTreeMap<{k_str}, _> = &({m}); let {k_tmp} = {k}; let {d_tmp} = {d}; {m_tmp}.get(&{k_tmp}).cloned().unwrap_or({d_tmp}) }}"
                                ),
                                dt,
                            ))
                        } else {
                            let k_str = kty.rust_type_str()?;
                            let v_str = dt.rust_type_str()?;
                            Ok((
                                format!(
                                    "{{ let {m_tmp}: std::collections::BTreeMap<{k_str}, {v_str}> = ({m}); let {k_tmp} = {k}; let {d_tmp} = {d}; {m_tmp}.get(&{k_tmp}).cloned().unwrap_or({d_tmp}) }}"
                                ),
                                dt,
                            ))
                        }
                    }
                    _ => Err(unsupported("mget_or_non_map")),
                }
            }
            ("mset", 3) => {
                let (m, mty) = self.emit_expr(&args[0], true)?;
                let (k_hint, v_hint) = match &mty {
                    RustTy::Map(k, v) => (Some(k.as_ref()), Some(v.as_ref())),
                    _ => (None, None),
                };
                let (k, kty) = self.emit_expr_hint(&args[1], true, k_hint)?;
                let (v, vty) = self.emit_expr_hint(&args[2], true, v_hint)?;
                if !kty.is_ord_map_key() {
                    return Err(unsupported(format!("map_key:{kty:?}")));
                }
                let (res_ty, kc, vc) = match mty {
                    RustTy::Map(ek, ev) => {
                        let kc = coerce_expr(k, &kty, &ek)?;
                        let vc = coerce_expr(v, &vty, &ev)?;
                        (RustTy::Map(ek, ev), kc, vc)
                    }
                    RustTy::MapUnknown => (RustTy::Map(Box::new(kty), Box::new(vty)), k, v),
                    _ => return Err(unsupported("mset_non_map")),
                };
                Ok((
                    format!("{{ let mut __m = {m}; __m.insert({kc}, {vc}); __m }}"),
                    res_ty,
                ))
            }
            ("mhas", 2) => {
                let (m, mty) = self.emit_expr(&args[0], false)?;
                let (k, kty) = self.emit_expr(&args[1], false)?;
                match mty {
                    RustTy::Map(ek, _) => {
                        let kc = coerce_expr(k, &kty, &ek)?;
                        Ok((format!("({m}).contains_key(&({kc}))"), RustTy::Bool))
                    }
                    RustTy::MapUnknown => {
                        if !kty.is_ord_map_key() {
                            return Err(unsupported(format!("map_key:{kty:?}")));
                        }
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("({m}).contains_key(&({k}))"), RustTy::Bool))
                        } else {
                            let k_str = kty.rust_type_str()?;
                            Ok((
                                format!(
                                    "{{ let __m: std::collections::BTreeMap<{k_str}, f64> = ({m}); __m.contains_key(&({k})) }}"
                                ),
                                RustTy::Bool,
                            ))
                        }
                    }
                    _ => Err(unsupported("mhas_non_map")),
                }
            }
            ("mkeys", 1) => {
                let (m, mty) = self.emit_expr(&args[0], false)?;
                match mty {
                    RustTy::Map(ek, _) => Ok((
                        format!("({m}).keys().cloned().collect::<Vec<_>>()"),
                        RustTy::List(ek),
                    )),
                    RustTy::MapUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((
                                format!("({m}).keys().cloned().collect::<Vec<_>>()"),
                                RustTy::ListUnknown,
                            ))
                        } else {
                            Ok((
                                format!(
                                    "{{ let __m: std::collections::BTreeMap<String, f64> = ({m}); __m.keys().cloned().collect::<Vec<String>>() }}"
                                ),
                                RustTy::List(Box::new(RustTy::Text)),
                            ))
                        }
                    }
                    _ => Err(unsupported("mkeys_non_map")),
                }
            }
            ("mvals", 1) => {
                let (m, mty) = self.emit_expr(&args[0], false)?;
                match mty {
                    RustTy::Map(_, ev) => Ok((
                        format!("({m}).values().cloned().collect::<Vec<_>>()"),
                        RustTy::List(ev),
                    )),
                    RustTy::MapUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((
                                format!("({m}).values().cloned().collect::<Vec<_>>()"),
                                RustTy::ListUnknown,
                            ))
                        } else {
                            Ok((
                                format!(
                                    "{{ let __m: std::collections::BTreeMap<String, f64> = ({m}); __m.values().cloned().collect::<Vec<f64>>() }}"
                                ),
                                RustTy::List(Box::new(RustTy::Num)),
                            ))
                        }
                    }
                    _ => Err(unsupported("mvals_non_map")),
                }
            }
            ("mdel", 2) => {
                let (m, mty) = self.emit_expr(&args[0], true)?;
                let (k, kty) = self.emit_expr(&args[1], false)?;
                match mty {
                    RustTy::Map(ek, ev) => {
                        let kc = coerce_expr(k, &kty, &ek)?;
                        Ok((
                            format!("{{ let mut __m = {m}; __m.remove(&({kc})); __m }}"),
                            RustTy::Map(ek, ev),
                        ))
                    }
                    RustTy::MapUnknown => {
                        if !kty.is_ord_map_key() {
                            return Err(unsupported(format!("map_key:{kty:?}")));
                        }
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((
                                format!("{{ let mut __m = {m}; __m.remove(&({k})); __m }}"),
                                RustTy::MapUnknown,
                            ))
                        } else {
                            let k_str = kty.rust_type_str()?;
                            Ok((
                                format!(
                                    "{{ let mut __m: std::collections::BTreeMap<{k_str}, f64> = ({m}); __m.remove(&({k})); __m }}"
                                ),
                                RustTy::Map(Box::new(kty), Box::new(RustTy::Num)),
                            ))
                        }
                    }
                    _ => Err(unsupported("mdel_non_map")),
                }
            }
            // ── Text builtins ──
            ("str", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).ilo_fmt()"), RustTy::Text))
            }
            ("num", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                match ty {
                    RustTy::Text => Ok((
                        format!(
                            "{{ let __s = &({a}); __s.trim_matches(|c: char| c.is_ascii_whitespace()).parse::<f64>().map_err(|_| __s.clone()) }}"
                        ),
                        RustTy::Result(Box::new(RustTy::Num), Box::new(RustTy::Text)),
                    )),
                    RustTy::Num => Ok((
                        format!("Ok::<f64, String>({a})"),
                        RustTy::Result(Box::new(RustTy::Num), Box::new(RustTy::Text)),
                    )),
                    RustTy::Int => Ok((
                        format!("Ok::<f64, String>(({a}) as f64)"),
                        RustTy::Result(Box::new(RustTy::Num), Box::new(RustTy::Text)),
                    )),
                    _ => Err(unsupported("num_non_text_or_num")),
                }
            }
            ("trm", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                if ty != RustTy::Text {
                    return Err(unsupported("trm_non_text"));
                }
                Ok((format!("({a}).trim().to_string()"), RustTy::Text))
            }
            ("upr", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                if ty != RustTy::Text {
                    return Err(unsupported("upr_non_text"));
                }
                Ok((format!("({a}).to_uppercase()"), RustTy::Text))
            }
            ("lwr", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                if ty != RustTy::Text {
                    return Err(unsupported("lwr_non_text"));
                }
                Ok((format!("({a}).to_lowercase()"), RustTy::Text))
            }
            ("chars", 1) => {
                let (s, st) = self.emit_expr(&args[0], false)?;
                if st != RustTy::Text {
                    return Err(unsupported("chars_non_text"));
                }
                Ok((
                    format!("({s}).chars().map(|c| c.to_string()).collect::<Vec<String>>()"),
                    RustTy::List(Box::new(RustTy::Text)),
                ))
            }
            ("spl", 2) => {
                let (s, st) = self.emit_expr(&args[0], false)?;
                let (d, dt) = self.emit_expr(&args[1], false)?;
                if st != RustTy::Text || dt != RustTy::Text {
                    return Err(unsupported("spl_non_text"));
                }
                Ok((
                    format!(
                        "({s}).split(({d}).as_str()).map(|__p| __p.to_string()).collect::<Vec<String>>()"
                    ),
                    RustTy::List(Box::new(RustTy::Text)),
                ))
            }
            ("cat", 2) => {
                let (xs, xst) = self.emit_expr(&args[0], false)?;
                let (sep, sept) = self.emit_expr(&args[1], false)?;
                if sept != RustTy::Text {
                    return Err(unsupported("cat_non_text_sep"));
                }
                match xst {
                    RustTy::List(inner) if *inner == RustTy::Text => {
                        Ok((format!("({xs}).join(({sep}).as_str())"), RustTy::Text))
                    }
                    RustTy::List(_) => Ok((
                        format!(
                            "({xs}).iter().map(|__x| __x.ilo_fmt()).collect::<Vec<String>>().join(({sep}).as_str())"
                        ),
                        RustTy::Text,
                    )),
                    _ => Err(unsupported("cat_non_list")),
                }
            }
            ("rpl", 3) => {
                let (s, st) = self.emit_expr(&args[0], false)?;
                let (from, ft) = self.emit_expr(&args[1], false)?;
                let (to, tt) = self.emit_expr(&args[2], false)?;
                if st != RustTy::Text || ft != RustTy::Text || tt != RustTy::Text {
                    return Err(unsupported("rpl_non_text"));
                }
                Ok((
                    format!("({s}).replace(({from}).as_str(), ({to}).as_str())"),
                    RustTy::Text,
                ))
            }
            ("has", 2) => {
                let (c, ct) = self.emit_expr(&args[0], false)?;
                match ct {
                    RustTy::Text => {
                        let (sub, subt) = self.emit_expr(&args[1], false)?;
                        if subt != RustTy::Text {
                            return Err(unsupported("has_text_non_text"));
                        }
                        Ok((format!("({c}).contains(({sub}).as_str())"), RustTy::Bool))
                    }
                    RustTy::List(inner) => {
                        let (item, it) = self.emit_expr_hint(&args[1], false, Some(&inner))?;
                        let ic = coerce_expr(item, &it, &inner)?;
                        Ok((format!("({c}).contains(&({ic}))"), RustTy::Bool))
                    }
                    _ => Err(unsupported("has_unsupported_collection")),
                }
            }
            // ── List builtins ──
            ("hd", 1) => {
                let list_hint = expected.map(|t| RustTy::List(Box::new(t.clone())));
                let (xs, xst) = self.emit_expr_hint(&args[0], false, list_hint.as_ref())?;
                match xst {
                    RustTy::List(inner) => Ok((format!("__ilo_hd(&({xs}))"), *inner)),
                    RustTy::ListUnknown => {
                        let inner = expected.cloned().unwrap_or(RustTy::Num);
                        let inner_str = inner.rust_type_str()?;
                        Ok((
                            format!("{{ let __xs: Vec<{inner_str}> = ({xs}); __ilo_hd(&__xs) }}"),
                            inner,
                        ))
                    }
                    _ => Err(unsupported("hd_non_list")),
                }
            }
            ("tl", 1) => {
                let (xs, xst) = self.emit_expr_hint(&args[0], false, expected)?;
                match xst {
                    RustTy::List(inner) => Ok((format!("__ilo_tl(&({xs}))"), RustTy::List(inner))),
                    RustTy::ListUnknown => {
                        let inner = match expected {
                            Some(RustTy::List(i)) => (**i).clone(),
                            _ => RustTy::Num,
                        };
                        let inner_str = inner.rust_type_str()?;
                        Ok((
                            format!("{{ let __xs: Vec<{inner_str}> = ({xs}); __ilo_tl(&__xs) }}"),
                            RustTy::List(Box::new(inner)),
                        ))
                    }
                    _ => Err(unsupported("tl_non_list")),
                }
            }
            ("at", 2) => {
                let (xs, xst) = self.emit_expr(&args[0], false)?;
                let idx = self.emit_f64_arg(&args[1])?;
                match xst {
                    RustTy::List(inner) => Ok((format!("__ilo_at(&({xs}), {idx})"), *inner)),
                    _ => Err(unsupported("at_non_list")),
                }
            }
            ("lst", 3) => {
                let (xs, xst) = self.emit_expr(&args[0], false)?;
                let idx = self.emit_f64_arg(&args[1])?;
                let RustTy::List(inner) = xst else {
                    return Err(unsupported("lst_non_list"));
                };
                let (val, vt) = self.emit_expr_hint(&args[2], true, Some(&inner))?;
                let vc = coerce_expr(val, &vt, &inner)?;
                Ok((
                    format!("__ilo_lst(&({xs}), {idx}, {vc})"),
                    RustTy::List(inner),
                ))
            }
            ("rev", 1) => {
                let (xs, xst) = self.emit_expr(&args[0], true)?;
                match xst {
                    RustTy::List(inner) => Ok((
                        format!("{{ let mut __v = {xs}; __v.reverse(); __v }}"),
                        RustTy::List(inner),
                    )),
                    RustTy::Text => Ok((
                        format!("({xs}).chars().rev().collect::<String>()"),
                        RustTy::Text,
                    )),
                    _ => Err(unsupported("rev_unsupported")),
                }
            }
            ("srt", 1) => {
                let (xs, xst) = self.emit_expr(&args[0], true)?;
                match xst {
                    RustTy::List(inner) if *inner == RustTy::Num => Ok((
                        format!(
                            "{{ let mut __v = {xs}; __v.sort_by(|a, b| a.total_cmp(b)); __v }}"
                        ),
                        RustTy::List(inner),
                    )),
                    RustTy::List(inner)
                        if matches!(*inner, RustTy::Int | RustTy::Text | RustTy::Bool) =>
                    {
                        Ok((
                            format!("{{ let mut __v = {xs}; __v.sort(); __v }}"),
                            RustTy::List(inner),
                        ))
                    }
                    _ => Err(unsupported("srt_unsupported")),
                }
            }
            ("srt", 2) => {
                let (fname, sig, cap_lets, cap_args, xs_code, elem_ty) =
                    if self.hof_needs_item_types(&args[0], 1) {
                        let (xs_code, xs_ty) = self.emit_expr(&args[1], false)?;
                        let RustTy::List(inner) = xs_ty else {
                            return Err(unsupported("srt_non_list"));
                        };
                        let elem_ty = *inner;
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[Some(elem_ty.clone())])?;
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    } else {
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[])?;
                        let elem_hint = RustTy::List(Box::new(sig.params[0].1.clone()));
                        let (xs_code, xs_ty) =
                            self.emit_expr_hint(&args[1], false, Some(&elem_hint))?;
                        let elem_ty = match xs_ty {
                            RustTy::List(inner) => *inner,
                            RustTy::ListUnknown => sig.params[0].1.clone(),
                            _ => return Err(unsupported("srt_non_list")),
                        };
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    };
                let item_var = self.fresh_tmp("item");
                let pairs_var = self.fresh_tmp("pairs");
                let mut call_args = Vec::new();
                if sig.uses_io {
                    call_args.push("__ilo_out".to_string());
                }
                let item_expr = if elem_ty.is_copy() {
                    coerce_expr(item_var.clone(), &elem_ty, &sig.params[0].1)?
                } else {
                    coerce_expr(format!("{item_var}.clone()"), &elem_ty, &sig.params[0].1)?
                };
                call_args.push(item_expr);
                call_args.extend(cap_args);
                let cmp_expr = match sig.ret {
                    RustTy::Num => "a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)",
                    RustTy::Int | RustTy::Text => "a.0.cmp(&b.0)",
                    RustTy::Bool => "std::cmp::Ordering::Equal",
                    _ => return Err(unsupported("srt_key_unsupported")),
                };
                let code = format!(
                    "{{ {cap_lets}let mut {pairs_var} = Vec::new(); for {item_var} in (&({xs_code})).iter() {{ let {item_var} = (*{item_var}).clone(); let __k = {fname}({}); {pairs_var}.push((__k, {item_var})); }} {pairs_var}.sort_by(|a, b| {cmp_expr}); {pairs_var}.into_iter().map(|(_, v)| v).collect::<Vec<_>>() }}",
                    call_args.join(", ")
                );
                Ok((code, RustTy::List(Box::new(elem_ty))))
            }
            ("take", 2) => {
                let n = self.emit_f64_arg(&args[0])?;
                let (xs, xst) = self.emit_expr(&args[1], false)?;
                match xst {
                    RustTy::List(inner) => {
                        Ok((format!("__ilo_take({n}, &({xs}))"), RustTy::List(inner)))
                    }
                    RustTy::Text => Ok((format!("__ilo_take_str({n}, &({xs}))"), RustTy::Text)),
                    _ => Err(unsupported("take_non_list")),
                }
            }
            ("drop", 2) => {
                let n = self.emit_f64_arg(&args[0])?;
                let (xs, xst) = self.emit_expr(&args[1], false)?;
                match xst {
                    RustTy::List(inner) => {
                        Ok((format!("__ilo_drop({n}, &({xs}))"), RustTy::List(inner)))
                    }
                    RustTy::Text => Ok((format!("__ilo_drop_str({n}, &({xs}))"), RustTy::Text)),
                    _ => Err(unsupported("drop_non_list")),
                }
            }
            ("unq", 1) => {
                let (xs, xst) = self.emit_expr(&args[0], false)?;
                match xst {
                    RustTy::List(inner) => Ok((format!("__ilo_unq(&({xs}))"), RustTy::List(inner))),
                    _ => Err(unsupported("unq_non_list")),
                }
            }
            ("flat", 1) => {
                let list_hint = expected.map(|t| RustTy::List(Box::new(t.clone())));
                let (xs, xst) = self.emit_expr_hint(&args[0], false, list_hint.as_ref())?;
                match xst {
                    RustTy::List(outer_inner) => match *outer_inner {
                        RustTy::List(inner) => {
                            let inner_str = inner.rust_type_str()?;
                            let res_var = self.fresh_tmp("flat");
                            Ok((
                                format!(
                                    "{{ let mut {res_var}: Vec<{inner_str}> = Vec::new(); for __sub in (&({xs})).iter() {{ {res_var}.extend(__sub.iter().cloned()); }} {res_var} }}"
                                ),
                                RustTy::List(inner),
                            ))
                        }
                        RustTy::ListUnknown => {
                            let inner = match expected {
                                Some(RustTy::List(i)) => (**i).clone(),
                                _ => RustTy::Num,
                            };
                            let inner_str = inner.rust_type_str()?;
                            let res_var = self.fresh_tmp("flat");
                            Ok((
                                format!(
                                    "{{ let __xs: &Vec<Vec<{inner_str}>> = &({xs}); let mut {res_var}: Vec<{inner_str}> = Vec::new(); for __sub in __xs.iter() {{ {res_var}.extend(__sub.iter().cloned()); }} {res_var} }}"
                                ),
                                RustTy::List(Box::new(inner)),
                            ))
                        }
                        _ => Err(unsupported("flat_non_nested_list")),
                    },
                    RustTy::ListUnknown => {
                        let inner = match expected {
                            Some(RustTy::List(i)) => (**i).clone(),
                            _ => RustTy::Num,
                        };
                        let inner_str = inner.rust_type_str()?;
                        let res_var = self.fresh_tmp("flat");
                        Ok((
                            format!(
                                "{{ let __xs: &Vec<Vec<{inner_str}>> = &({xs}); let mut {res_var}: Vec<{inner_str}> = Vec::new(); for __sub in __xs.iter() {{ {res_var}.extend(__sub.iter().cloned()); }} {res_var} }}"
                            ),
                            RustTy::List(Box::new(inner)),
                        ))
                    }
                    _ => Err(unsupported("flat_non_list")),
                }
            }
            ("range" | "rng", 2) => {
                let a = self.emit_f64_arg(&args[0])?;
                let b = self.emit_f64_arg(&args[1])?;
                Ok((
                    format!("__ilo_range({a}, {b})"),
                    RustTy::List(Box::new(RustTy::Num)),
                ))
            }
            // ── Higher-order functions (`map`, `flt`, `fld`, `flatmap`) ──
            ("map", 2) => {
                let (fname, sig, cap_lets, cap_args, xs_code, elem_ty) =
                    if self.hof_needs_item_types(&args[0], 1) {
                        let (xs_code, xs_ty) = self.emit_expr(&args[1], false)?;
                        let RustTy::List(inner) = xs_ty else {
                            return Err(unsupported("map_non_list"));
                        };
                        let elem_ty = *inner;
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[Some(elem_ty.clone())])?;
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    } else {
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[])?;
                        let elem_hint = RustTy::List(Box::new(sig.params[0].1.clone()));
                        let (xs_code, xs_ty) =
                            self.emit_expr_hint(&args[1], false, Some(&elem_hint))?;
                        let elem_ty = match xs_ty {
                            RustTy::List(inner) => *inner,
                            RustTy::ListUnknown => sig.params[0].1.clone(),
                            _ => return Err(unsupported("map_non_list")),
                        };
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    };
                let item_var = self.fresh_tmp("item");
                let res_var = self.fresh_tmp("mapped");
                let mut call_args = Vec::new();
                if sig.uses_io {
                    call_args.push("__ilo_out".to_string());
                }
                let item_expr = if elem_ty.is_copy() {
                    coerce_expr(item_var.clone(), &elem_ty, &sig.params[0].1)?
                } else {
                    coerce_expr(format!("{item_var}.clone()"), &elem_ty, &sig.params[0].1)?
                };
                call_args.push(item_expr);
                call_args.extend(cap_args);
                let ret_str = sig.ret.rust_type_str()?;
                let code = format!(
                    "{{ {cap_lets}let __xs = &({xs_code}); let mut {res_var}: Vec<{ret_str}> = Vec::with_capacity(__xs.len()); for {item_var} in __xs.iter() {{ let {item_var} = (*{item_var}).clone(); {res_var}.push({fname}({})); }} {res_var} }}",
                    call_args.join(", ")
                );
                Ok((code, RustTy::List(Box::new(sig.ret))))
            }
            ("flt", 2) => {
                let (fname, sig, cap_lets, cap_args, xs_code, elem_ty, xs_needs_ty) =
                    if self.hof_needs_item_types(&args[0], 1) {
                        let (xs_code, xs_ty) = self.emit_expr_hint(&args[1], false, expected)?;
                        let (elem_ty, xs_needs_ty) = match xs_ty {
                            RustTy::List(inner) => (*inner, false),
                            RustTy::ListUnknown => match expected {
                                Some(RustTy::List(inner)) => ((**inner).clone(), true),
                                _ => return Err(unsupported("flt_non_list")),
                            },
                            _ => return Err(unsupported("flt_non_list")),
                        };
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[Some(elem_ty.clone())])?;
                        (
                            fname,
                            sig,
                            cap_lets,
                            cap_args,
                            xs_code,
                            elem_ty,
                            xs_needs_ty,
                        )
                    } else {
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[])?;
                        let elem_hint = RustTy::List(Box::new(sig.params[0].1.clone()));
                        let (xs_code, xs_ty) =
                            self.emit_expr_hint(&args[1], false, Some(&elem_hint))?;
                        let (elem_ty, xs_needs_ty) = match xs_ty {
                            RustTy::List(inner) => (*inner, false),
                            RustTy::ListUnknown => (sig.params[0].1.clone(), true),
                            _ => return Err(unsupported("flt_non_list")),
                        };
                        (
                            fname,
                            sig,
                            cap_lets,
                            cap_args,
                            xs_code,
                            elem_ty,
                            xs_needs_ty,
                        )
                    };
                if sig.ret != RustTy::Bool {
                    return Err(unsupported("flt_non_bool_predicate"));
                }
                let item_var = self.fresh_tmp("item");
                let res_var = self.fresh_tmp("filtered");
                let mut call_args = Vec::new();
                if sig.uses_io {
                    call_args.push("__ilo_out".to_string());
                }
                let item_expr = if elem_ty.is_copy() {
                    coerce_expr(item_var.clone(), &elem_ty, &sig.params[0].1)?
                } else {
                    coerce_expr(format!("{item_var}.clone()"), &elem_ty, &sig.params[0].1)?
                };
                call_args.push(item_expr);
                call_args.extend(cap_args);
                let elem_str = elem_ty.rust_type_str()?;
                let xs_bind = if xs_needs_ty {
                    format!("let __xs: &Vec<{elem_str}> = &({xs_code});")
                } else {
                    format!("let __xs = &({xs_code});")
                };
                let code = format!(
                    "{{ {cap_lets}{xs_bind} let mut {res_var}: Vec<{elem_str}> = Vec::new(); for {item_var} in __xs.iter() {{ let {item_var} = (*{item_var}).clone(); if {fname}({}) {{ {res_var}.push({item_var}); }} }} {res_var} }}",
                    call_args.join(", ")
                );
                Ok((code, RustTy::List(Box::new(elem_ty))))
            }
            ("fld", 3) => {
                let (
                    fname,
                    sig,
                    cap_lets,
                    cap_args,
                    xs_code,
                    elem_ty,
                    init_coerced,
                    acc_ty,
                    item_param_ty,
                ) = if self.hof_needs_item_types(&args[0], 2) {
                    let (xs_code, xs_ty) = self.emit_expr(&args[1], false)?;
                    let RustTy::List(inner) = xs_ty else {
                        return Err(unsupported("fld_non_list"));
                    };
                    let elem_ty = *inner;
                    let (init_code, init_ty) = self.emit_expr_hint(&args[2], true, expected)?;
                    let acc_hint = if matches!(
                        init_ty,
                        RustTy::ListUnknown | RustTy::NilUnknown | RustTy::MapUnknown
                    ) {
                        expected.cloned()
                    } else {
                        Some(init_ty.clone())
                    };
                    let (fname, sig, cap_lets, cap_args) =
                        self.resolve_hof_callback(&args[0], 2, &[acc_hint, Some(elem_ty.clone())])?;
                    let acc_ty = sig.params[0].1.clone();
                    let item_param_ty = sig.params[1].1.clone();
                    let init_coerced = coerce_expr(init_code, &init_ty, &acc_ty)?;
                    (
                        fname,
                        sig,
                        cap_lets,
                        cap_args,
                        xs_code,
                        elem_ty,
                        init_coerced,
                        acc_ty,
                        item_param_ty,
                    )
                } else {
                    let (fname, sig, cap_lets, cap_args) =
                        self.resolve_hof_callback(&args[0], 2, &[])?;
                    let acc_ty = sig.params[0].1.clone();
                    let item_param_ty = sig.params[1].1.clone();
                    let list_hint = RustTy::List(Box::new(item_param_ty.clone()));
                    let (xs_code, xs_ty) =
                        self.emit_expr_hint(&args[1], false, Some(&list_hint))?;
                    let elem_ty = match xs_ty {
                        RustTy::List(inner) => *inner,
                        RustTy::ListUnknown => item_param_ty.clone(),
                        _ => return Err(unsupported("fld_non_list")),
                    };
                    let (init_code, init_ty) =
                        self.emit_expr_hint(&args[2], true, Some(&acc_ty))?;
                    let init_coerced = coerce_expr(init_code, &init_ty, &acc_ty)?;
                    (
                        fname,
                        sig,
                        cap_lets,
                        cap_args,
                        xs_code,
                        elem_ty,
                        init_coerced,
                        acc_ty,
                        item_param_ty,
                    )
                };
                let acc_var = self.fresh_tmp("acc");
                let item_var = self.fresh_tmp("item");
                let mut call_args = Vec::new();
                if sig.uses_io {
                    call_args.push("__ilo_out".to_string());
                }
                call_args.push(acc_var.clone());
                let item_expr = if elem_ty.is_copy() {
                    coerce_expr(item_var.clone(), &elem_ty, &item_param_ty)?
                } else {
                    coerce_expr(format!("{item_var}.clone()"), &elem_ty, &item_param_ty)?
                };
                call_args.push(item_expr);
                call_args.extend(cap_args);
                let acc_str = acc_ty.rust_type_str()?;
                let next_call = coerce_expr(
                    format!("{fname}({})", call_args.join(", ")),
                    &sig.ret,
                    &acc_ty,
                )?;
                let code = format!(
                    "{{ {cap_lets}let mut {acc_var}: {acc_str} = {init_coerced}; for {item_var} in (&({xs_code})).iter() {{ let {item_var} = (*{item_var}).clone(); {acc_var} = {next_call}; }} {acc_var} }}"
                );
                Ok((code, acc_ty))
            }
            ("flatmap", 2) => {
                let (fname, sig, cap_lets, cap_args, xs_code, elem_ty) =
                    if self.hof_needs_item_types(&args[0], 1) {
                        let (xs_code, xs_ty) = self.emit_expr(&args[1], false)?;
                        let RustTy::List(inner) = xs_ty else {
                            return Err(unsupported("flatmap_non_list"));
                        };
                        let elem_ty = *inner;
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[Some(elem_ty.clone())])?;
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    } else {
                        let (fname, sig, cap_lets, cap_args) =
                            self.resolve_hof_callback(&args[0], 1, &[])?;
                        let elem_hint = RustTy::List(Box::new(sig.params[0].1.clone()));
                        let (xs_code, xs_ty) =
                            self.emit_expr_hint(&args[1], false, Some(&elem_hint))?;
                        let elem_ty = match xs_ty {
                            RustTy::List(inner) => *inner,
                            RustTy::ListUnknown => sig.params[0].1.clone(),
                            _ => return Err(unsupported("flatmap_non_list")),
                        };
                        (fname, sig, cap_lets, cap_args, xs_code, elem_ty)
                    };
                let RustTy::List(out_inner) = sig.ret.clone() else {
                    return Err(unsupported("flatmap_non_list_return"));
                };
                let item_var = self.fresh_tmp("item");
                let res_var = self.fresh_tmp("flat");
                let mut call_args = Vec::new();
                if sig.uses_io {
                    call_args.push("__ilo_out".to_string());
                }
                let item_expr = if elem_ty.is_copy() {
                    coerce_expr(item_var.clone(), &elem_ty, &sig.params[0].1)?
                } else {
                    coerce_expr(format!("{item_var}.clone()"), &elem_ty, &sig.params[0].1)?
                };
                call_args.push(item_expr);
                call_args.extend(cap_args);
                let inner_str = out_inner.rust_type_str()?;
                let code = format!(
                    "{{ {cap_lets}let mut {res_var}: Vec<{inner_str}> = Vec::new(); for {item_var} in (&({xs_code})).iter() {{ let {item_var} = (*{item_var}).clone(); {res_var}.extend({fname}({})); }} {res_var} }}",
                    call_args.join(", ")
                );
                Ok((code, RustTy::List(out_inner)))
            }
            ("fmt2", 2) => {
                let val = self.emit_f64_arg(&args[0])?;
                let dec = self.emit_f64_arg(&args[1])?;
                Ok((format!("__ilo_fmt2({val}, {dec})"), RustTy::Text))
            }
            ("fmt", n) if n >= 1 => {
                let (tpl_code, tpl_ty) = self.emit_expr(&args[0], false)?;
                if tpl_ty != RustTy::Text {
                    return Err(unsupported("fmt_non_text_template"));
                }
                let mut fmt_args = Vec::with_capacity(n - 1);
                for arg in &args[1..] {
                    let (ac, aty) = self.emit_expr(arg, false)?;
                    match aty {
                        RustTy::Num => fmt_args.push(format!("__IloFmtArg::Num({ac})")),
                        RustTy::Int => fmt_args.push(format!("__IloFmtArg::Num(({ac}) as f64)")),
                        RustTy::ListUnknown => fmt_args.push(format!(
                            "{{ let __v: Vec<f64> = {ac}; __IloFmtArg::Text(__v.ilo_fmt()) }}"
                        )),
                        RustTy::MapUnknown => fmt_args.push(format!(
                            "{{ let __m: std::collections::BTreeMap<String, f64> = {ac}; __IloFmtArg::Text(__m.ilo_fmt()) }}"
                        )),
                        RustTy::NilUnknown => fmt_args.push(format!(
                            "{{ let __o: Option<f64> = {ac}; __IloFmtArg::Text(__o.ilo_fmt()) }}"
                        )),
                        _ => fmt_args.push(format!("__IloFmtArg::Text(({ac}).ilo_fmt())")),
                    }
                }
                Ok((
                    format!(
                        "__ilo_fmt(({tpl_code}).as_str(), &[{}])",
                        fmt_args.join(", ")
                    ),
                    RustTy::Text,
                ))
            }
            ("slc", 3) => {
                let (col, cty) = self.emit_expr_hint(&args[0], false, expected)?;
                let start = self.emit_f64_arg(&args[1])?;
                let end = self.emit_f64_arg(&args[2])?;
                match cty {
                    RustTy::Text => Ok((
                        format!("__ilo_slc_str(({col}).as_str(), {start}, {end})"),
                        RustTy::Text,
                    )),
                    RustTy::List(inner) => Ok((
                        format!("__ilo_slc_list(&({col}), {start}, {end})"),
                        RustTy::List(inner),
                    )),
                    RustTy::ListUnknown => {
                        let inner = match expected {
                            Some(RustTy::List(i)) => (**i).clone(),
                            _ => RustTy::Num,
                        };
                        let inner_str = inner.rust_type_str()?;
                        Ok((
                            format!(
                                "{{ let __xs: Vec<{inner_str}> = ({col}); __ilo_slc_list(&__xs, {start}, {end}) }}"
                            ),
                            RustTy::List(Box::new(inner)),
                        ))
                    }
                    _ => Err(unsupported("slc_unsupported_collection")),
                }
            }
            ("default-on-err", 2) => {
                // Runtime evaluation order is strictly left-to-right (`__r`, then `__d`).
                // When `args[0]` is a bare `Expr::Err(_)` it has no intrinsic `Ok` type,
                // so emit `args[1]` first to recover the concrete `Ok` type for `args[0]`.
                // Otherwise infer a non-codegen hint for `args[0]` and pass `args[0]`'s
                // concrete `ok_ty` into `args[1]` (so `prnt []` / `[]` / `nil` fallbacks
                // inherit the exact element type).
                let r_tmp = self.fresh_tmp("doe_r");
                let d_tmp = self.fresh_tmp("doe_d");
                if matches!(&args[0], Expr::Err(_)) {
                    let (def, dty) = self.emit_expr_hint(&args[1], true, expected)?;
                    let ok_hint = expected.cloned().or_else(|| {
                        if matches!(dty, RustTy::ListUnknown | RustTy::NilUnknown) {
                            None
                        } else {
                            Some(dty.clone())
                        }
                    });
                    let res_hint =
                        ok_hint.map(|ok| RustTy::Result(Box::new(ok), Box::new(RustTy::Text)));
                    let (r, rty) = self.emit_expr_hint(&args[0], true, res_hint.as_ref())?;
                    let ok_ty = match rty {
                        RustTy::Result(ok, _) => *ok,
                        _ => return Err(unsupported("default_on_err_non_result")),
                    };
                    let def_c = coerce_expr(def, &dty, &ok_ty)?;
                    return Ok((
                        format!(
                            "{{ let {r_tmp} = ({r}); let {d_tmp} = ({def_c}); match {r_tmp} {{ Ok(__v) => __v, Err(_) => {d_tmp} }} }}"
                        ),
                        ok_ty,
                    ));
                }
                let mut flat_env: HashMap<String, RustTy> = HashMap::new();
                for sc in &self.scopes {
                    for (k, v) in sc {
                        flat_env.insert(k.clone(), v.clone());
                    }
                }
                let ok_hint = expected
                    .cloned()
                    .or_else(|| self.infer_quick_expr_ty(&args[1], &flat_env))
                    .filter(|t| !matches!(t, RustTy::ListUnknown | RustTy::NilUnknown));
                let res_hint =
                    ok_hint.map(|ok| RustTy::Result(Box::new(ok), Box::new(RustTy::Text)));
                let (r, rty) = self.emit_expr_hint(&args[0], true, res_hint.as_ref())?;
                let ok_ty = match rty {
                    RustTy::Result(ok, _) => *ok,
                    _ => return Err(unsupported("default_on_err_non_result")),
                };
                let (def, dty) = self.emit_expr_hint(&args[1], true, Some(&ok_ty))?;
                let def_c = coerce_expr(def, &dty, &ok_ty)?;
                Ok((
                    format!(
                        "{{ let {r_tmp} = ({r}); let {d_tmp} = ({def_c}); match {r_tmp} {{ Ok(__v) => __v, Err(_) => {d_tmp} }} }}"
                    ),
                    ok_ty,
                ))
            }
            // ── File / Stdin IO builtins (`/fs`, `/io`) ──
            ("rdin", 0) => Ok((
                "__ilo_rdin()".to_string(),
                RustTy::Result(Box::new(RustTy::Text), Box::new(RustTy::Text)),
            )),
            ("rdinl", 0) => Ok((
                "__ilo_rdinl()".to_string(),
                RustTy::Result(
                    Box::new(RustTy::List(Box::new(RustTy::Text))),
                    Box::new(RustTy::Text),
                ),
            )),
            ("rd", 1) => {
                let (p, pt) = self.emit_expr(&args[0], false)?;
                if pt != RustTy::Text {
                    return Err(unsupported("rd_non_text_path"));
                }
                Ok((
                    format!("__ilo_rd(&({p}))"),
                    RustTy::Result(Box::new(RustTy::Text), Box::new(RustTy::Text)),
                ))
            }
            ("wr", 2) => {
                let (p, pt) = self.emit_expr(&args[0], true)?;
                let (c, ct) = self.emit_expr(&args[1], false)?;
                if pt != RustTy::Text || ct != RustTy::Text {
                    return Err(unsupported("wr_non_text"));
                }
                Ok((
                    format!("__ilo_wr({p}, &({c}))"),
                    RustTy::Result(Box::new(RustTy::Text), Box::new(RustTy::Text)),
                ))
            }
            // ── Stdout IO builtins (`/io`) ──
            ("prnt", 1) => {
                let (a, ty) = self.emit_expr_hint(&args[0], true, expected)?;
                let tmp = self.fresh_tmp("prnt");
                if ty == RustTy::ListUnknown {
                    let target_ty = match expected {
                        Some(t @ RustTy::List(_)) => t.clone(),
                        _ => RustTy::List(Box::new(RustTy::Num)),
                    };
                    let ty_str = target_ty.rust_type_str()?;
                    Ok((
                        format!("{{ let {tmp}: {ty_str} = ({a}); __ilo_prnt(__ilo_out, {tmp}) }}"),
                        target_ty,
                    ))
                } else if ty == RustTy::NilUnknown {
                    let target_ty = match expected {
                        Some(t @ RustTy::Optional(_)) => t.clone(),
                        _ => RustTy::Optional(Box::new(RustTy::Num)),
                    };
                    let ty_str = target_ty.rust_type_str()?;
                    Ok((
                        format!("{{ let {tmp}: {ty_str} = ({a}); __ilo_prnt(__ilo_out, {tmp}) }}"),
                        target_ty,
                    ))
                } else {
                    Ok((
                        format!("{{ let {tmp} = ({a}); __ilo_prnt(__ilo_out, {tmp}) }}"),
                        ty,
                    ))
                }
            }
            ("prnt-u32-le", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                match &ty {
                    RustTy::List(inner) if **inner == RustTy::Int => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((
                                format!("__ilo_prnt_u32_le_i64(__ilo_out, &({a}))"),
                                RustTy::Num,
                            ))
                        } else {
                            let tmp = self.fresh_tmp("u32s");
                            Ok((
                                format!(
                                    "{{ let {tmp}: Vec<i64> = ({a}); __ilo_prnt_u32_le_i64(__ilo_out, &{tmp}) }}"
                                ),
                                RustTy::Num,
                            ))
                        }
                    }
                    RustTy::List(inner) if **inner == RustTy::Num => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("__ilo_prnt_u32_le(__ilo_out, &({a}))"), RustTy::Num))
                        } else {
                            let tmp = self.fresh_tmp("u32s");
                            Ok((
                                format!(
                                    "{{ let {tmp}: Vec<f64> = ({a}); __ilo_prnt_u32_le(__ilo_out, &{tmp}) }}"
                                ),
                                RustTy::Num,
                            ))
                        }
                    }
                    RustTy::ListUnknown => {
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("__ilo_prnt_u32_le(__ilo_out, &({a}))"), RustTy::Num))
                        } else {
                            let tmp = self.fresh_tmp("u32s");
                            Ok((
                                format!(
                                    "{{ let {tmp}: Vec<f64> = ({a}); __ilo_prnt_u32_le(__ilo_out, &{tmp}) }}"
                                ),
                                RustTy::Num,
                            ))
                        }
                    }
                    _ => Err(unsupported("prnt_u32_le_non_num_list")),
                }
            }
            _ => Err(unsupported(format!("builtin:{function}"))),
        }
    }
}

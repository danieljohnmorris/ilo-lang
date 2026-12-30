//! AST-to-Rust emitter for typed/pure/numeric/IO `ilo` programs.
//!
//! Fails closed with [`BackendError::UnsupportedFeature`] on any construct
//! outside the supported subset (records, maps, sums, closures, Option/Result,
//! non-`/io` effects, unsupported builtins) rather than emitting invalid Rust.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::ast::{
    BinOp, Decl, Effect, Expr, Literal, Program, Spanned, Stmt, Type, UnaryOp, UnwrapMode,
};
use crate::backend::BackendError;

const BACKEND: &str = "rust";

#[derive(Debug, Clone, PartialEq, Eq)]
enum RustTy {
    Num,
    Bool,
    Text,
    List(Box<RustTy>),
    /// Empty list literal `[]` before its element type is constrained by pushes/calls.
    ListUnknown,
}

impl RustTy {
    fn from_ast(ty: &Type) -> Result<Self, BackendError> {
        match ty {
            Type::Number | Type::U32 | Type::U64 | Type::I64 => Ok(RustTy::Num),
            Type::Bool => Ok(RustTy::Bool),
            Type::Text => Ok(RustTy::Text),
            Type::List(inner) => Ok(RustTy::List(Box::new(Self::from_ast(inner)?))),
            other => Err(unsupported(format!("type:{other:?}"))),
        }
    }

    fn rust_type_str(&self) -> Result<String, BackendError> {
        match self {
            RustTy::Num => Ok("f64".to_string()),
            RustTy::Bool => Ok("bool".to_string()),
            RustTy::Text => Ok("String".to_string()),
            RustTy::List(inner) => Ok(format!("Vec<{}>", inner.rust_type_str()?)),
            RustTy::ListUnknown => Ok("Vec<f64>".to_string()),
        }
    }

    fn is_copy(&self) -> bool {
        matches!(self, RustTy::Num | RustTy::Bool)
    }

    fn default_expr(&self) -> Result<String, BackendError> {
        match self {
            RustTy::Num => Ok("0.0_f64".to_string()),
            RustTy::Bool => Ok("false".to_string()),
            RustTy::Text => Ok("String::new()".to_string()),
            RustTy::List(_) | RustTy::ListUnknown => Ok("Vec::new()".to_string()),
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

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<(String, RustTy)>,
    ret: RustTy,
    uses_io: bool,
}

/// Emit a complete, standalone Rust source file for `program` with entry `entry`.
pub fn emit_program(program: &Program, entry: &str) -> Result<String, BackendError> {
    let mut fn_sigs: HashMap<String, FnSig> = HashMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    let mut fn_bodies: HashMap<String, &Vec<Spanned<Stmt>>> = HashMap::new();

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
                    if *eff != Effect::Io {
                        return Err(unsupported(format!("effect:{eff}")));
                    }
                }
                let mut r_params = Vec::with_capacity(params.len());
                for p in params {
                    r_params.push((p.name.clone(), RustTy::from_ast(&p.ty)?));
                }
                let r_ret = RustTy::from_ast(return_type)?;
                let direct_io = effect_sigils.contains(&Effect::Io) || body_calls_io_builtin(body);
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
            Decl::Const { .. }
            | Decl::VersionPragma { .. }
            | Decl::Test { .. }
            | Decl::Use { .. }
            | Decl::Alias { .. } => {}
            Decl::Tool { name, .. } => return Err(unsupported(format!("tool:{name}"))),
            Decl::TypeDef { name, .. } => return Err(unsupported(format!("record_type:{name}"))),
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

    // Propagate `uses_io` transitively through user function calls.
    loop {
        let mut changed = false;
        let io_fns: HashSet<String> = fn_sigs
            .iter()
            .filter(|(_, s)| s.uses_io)
            .map(|(k, _)| k.clone())
            .collect();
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

    let mut out = String::with_capacity(8192);
    out.push_str("// Generated by `ilo build --rs`\n");
    out.push_str("#![allow(unused_variables, unused_mut, unused_parens, dead_code, unreachable_code, clippy::all)]\n\n");
    out.push_str("use std::io::Write as _;\n\n");

    emit_runtime_helpers(&mut out);

    for name in &fn_order {
        let sig = &fn_sigs[name];
        let body = fn_bodies[name];
        let mut emitter = FnEmitter {
            fn_sigs: &fn_sigs,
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
fn __ilo_mod(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        eprintln!("runtime error[ILO-R003]: mod by zero: {} % {}", a, b);
        std::process::exit(1);
    }
    if a.fract() == 0.0
        && b.fract() == 0.0
        && a.abs() < 9_007_199_254_740_992.0
        && b.abs() < 9_007_199_254_740_992.0
    {
        ((a as i64) % (b as i64)) as f64
    } else {
        a % b
    }
}

#[inline(always)]
fn __ilo_clamp(x: f64, lo: f64, hi: f64) -> f64 {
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

struct __IloOut<'a> {
    stdout: std::io::StdoutLock<'a>,
    buf: Vec<u8>,
}

impl<'a> __IloOut<'a> {
    #[inline(always)]
    fn new(stdout: std::io::StdoutLock<'a>) -> Self {
        Self {
            stdout,
            buf: Vec::with_capacity(1 << 20),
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
        if self.buf.len() >= (1 << 20) {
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
                RustTy::List(_) | RustTy::ListUnknown => {
                    return Err(unsupported(format!("entry_list_param:{pname}")));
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
    if !suppress {
        out.push_str("    let _ = writeln!(&mut __ilo_out.buf, \"{}\", __res.ilo_fmt());\n");
    }
    out.push_str("    __ilo_out.flush();\n");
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
        Expr::Literal(_) | Expr::Ref(_) => false,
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
        Expr::MakeClosure { captures, .. } => captures.iter().any(|e| expr_calls_any(e, targets)),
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
    val_ty == ret_ty || matches!((val_ty, ret_ty), (RustTy::ListUnknown, RustTy::List(_)))
}

struct FnEmitter<'a> {
    fn_sigs: &'a HashMap<String, FnSig>,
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
                let _ = writeln!(out, "{pad}return {};", self.fn_ret.default_expr()?);
            }
            return Ok(out);
        }

        let last_idx = stmts.len() - 1;
        for (idx, spanned) in stmts.iter().enumerate() {
            let stmt_mode = if idx == last_idx {
                mode
            } else {
                TailMode::Discard
            };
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
                && let (Ok((s_code, RustTy::Num)), Ok((e_code, RustTy::Num))) =
                    (self.emit_expr(start, false), self.emit_expr(end, false))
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
                continue;
            }
            let chunk = self.emit_stmt(&spanned.node, stmt_mode, indent)?;
            out.push_str(&chunk);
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
    ) {
        match mode {
            TailMode::Discard => {}
            TailMode::Return => {
                if var_ty.is_copy() {
                    let _ = writeln!(out, "{pad}return {var_name};");
                } else {
                    let _ = writeln!(out, "{pad}return {var_name}.clone();");
                }
            }
            TailMode::Assign(acc) => {
                if ty_matches_ret(var_ty, &self.fn_ret) {
                    if var_ty.is_copy() {
                        let _ = writeln!(out, "{pad}{acc} = {var_name};");
                    } else {
                        let _ = writeln!(out, "{pad}{acc} = {var_name}.clone();");
                    }
                }
            }
        }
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
                    let (item_code, item_ty) = self.emit_expr(right, true)?;
                    let final_ty = if existing_ty == RustTy::ListUnknown {
                        let t = RustTy::List(Box::new(item_ty));
                        self.update_var_ty(name, t.clone());
                        t
                    } else {
                        existing_ty
                    };
                    let ident = var_ident(name);
                    let _ = writeln!(out, "{pad}{ident}.push({item_code});");
                    self.emit_tail_var(&ident, &final_ty, mode, &pad, &mut out);
                    return Ok(out);
                }

                let (val_code, val_ty) = self.emit_expr(value, true)?;
                let final_ty = if let Some(existing_ty) = self.lookup_var(name).cloned() {
                    if existing_ty == val_ty
                        || matches!(
                            (&existing_ty, &val_ty),
                            (RustTy::List(_), RustTy::ListUnknown)
                                | (RustTy::ListUnknown, RustTy::List(_))
                        )
                    {
                        let resolved = if existing_ty == RustTy::ListUnknown
                            && matches!(val_ty, RustTy::List(_))
                        {
                            self.update_var_ty(name, val_ty.clone());
                            val_ty
                        } else {
                            existing_ty
                        };
                        let _ = writeln!(out, "{pad}{} = {val_code};", var_ident(name));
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
                self.emit_tail_var(&ident, &final_ty, mode, &pad, &mut out);
            }
            Stmt::Return(expr) => {
                let (code, _) = self.emit_expr_hint(expr, true, Some(&self.fn_ret.clone()))?;
                let _ = writeln!(out, "{pad}return {code};");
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
                    // Braceless guard always early-returns from the enclosing function.
                    let _ = writeln!(out, "{pad}if {cond_code} {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(body, TailMode::Return, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                    if matches!(mode, TailMode::Return) {
                        let _ = writeln!(out, "{pad}return {};", self.fn_ret.default_expr()?);
                    }
                } else {
                    // Braced guard without else: conditional execution, does not early-return
                    // unless an inner `ret` or braceless guard executes.
                    let _ = writeln!(out, "{pad}if {cond_code} {{");
                    self.scopes.push(HashMap::new());
                    out.push_str(&self.emit_stmts(body, mode, indent + 1)?);
                    self.scopes.pop();
                    let _ = writeln!(out, "{pad}}}");
                    if matches!(mode, TailMode::Return) {
                        let _ = writeln!(out, "{pad}return {};", self.fn_ret.default_expr()?);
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
                if start_ty != RustTy::Num || end_ty != RustTy::Num {
                    return Err(unsupported("non_numeric_range"));
                }
                let loop_acc = if mode.is_discard() {
                    None
                } else {
                    let acc = self.fresh_tmp("loop_last");
                    let _ = writeln!(
                        out,
                        "{pad}let mut {acc}: {} = {};",
                        self.fn_ret.rust_type_str()?,
                        self.fn_ret.default_expr()?
                    );
                    Some(acc)
                };
                let body_mode = match loop_acc.as_deref() {
                    Some(acc) => TailMode::Assign(acc),
                    None => TailMode::Discard,
                };
                let loop_var = self.fresh_tmp("i");
                if let Some(step_expr) = step {
                    let (step_code, step_ty) = self.emit_expr(step_expr, false)?;
                    if step_ty != RustTy::Num {
                        return Err(unsupported("non_numeric_range_step"));
                    }
                    let next_var = self.fresh_tmp("next");
                    let end_var = self.fresh_tmp("end");
                    let step_var = self.fresh_tmp("step");
                    let _ = writeln!(out, "{pad}{{");
                    let _ = writeln!(
                        out,
                        "{pad}    let mut {next_var}: i64 = ({start_code}) as i64;"
                    );
                    let _ = writeln!(out, "{pad}    let {end_var}: i64 = ({end_code}) as i64;");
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
                    let _ = writeln!(
                        out,
                        "{pad}for {loop_var} in (({start_code}) as i64)..(({end_code}) as i64) {{"
                    );
                    self.scopes.push(HashMap::new());
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(binding.clone(), RustTy::Num);
                    let _ = writeln!(
                        out,
                        "{pad}    let mut {}: f64 = {loop_var} as f64;",
                        var_ident(binding)
                    );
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
                        // Always iterate an owned snapshot so mutating/appending to the
                        // collection variable inside the loop body never conflicts with
                        // Rust's borrow checker and matches ilo's snapshot semantics.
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
                        self.fn_ret.default_expr()?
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
                        self.fn_ret.default_expr()?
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
                        } else {
                            let _ = writeln!(out, "{pad}let _ = {code};");
                        }
                    }
                    TailMode::Return => {
                        let _ = writeln!(out, "{pad}return {code};");
                    }
                    TailMode::Assign(acc) => {
                        if ty_matches_ret(&ty, &self.fn_ret) {
                            let _ = writeln!(out, "{pad}{acc} = {code};");
                        } else if ty == RustTy::ListUnknown {
                            let _ = writeln!(out, "{pad}let _: Vec<f64> = {code};");
                        } else {
                            let _ = writeln!(out, "{pad}let _ = {code};");
                        }
                    }
                }
            }
            Stmt::Match { .. } => return Err(unsupported("match_stmt")),
            Stmt::Destructure { .. } => return Err(unsupported("destructure")),
            Stmt::Defer { .. } => return Err(unsupported("defer")),
        }

        Ok(out)
    }

    fn emit_bool_cond(&mut self, expr: &Expr, negated: bool) -> Result<String, BackendError> {
        let (code, ty) = self.emit_expr(expr, false)?;
        let b = match ty {
            RustTy::Bool => code,
            RustTy::Num => format!("(({code}) != 0.0)"),
            RustTy::Text => format!("(!({code}).is_empty())"),
            RustTy::List(_) => format!("(!({code}).is_empty())"),
            RustTy::ListUnknown => format!("(__ilo_len_f64(&({code})) != 0.0)"),
        };
        if negated {
            Ok(format!("!({b})"))
        } else {
            Ok(b)
        }
    }

    /// Emit an expression without an expected-type hint.
    fn emit_expr(&mut self, expr: &Expr, owned: bool) -> Result<(String, RustTy), BackendError> {
        self.emit_expr_hint(expr, owned, None)
    }

    /// Emit an expression with an optional expected-type hint (used to give
    /// empty list literals `[]` their caller-required element type).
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
                    let s = format!("{n:?}_f64");
                    Ok((s, RustTy::Num))
                }
                Literal::Bool(b) => Ok((if *b { "true" } else { "false" }.into(), RustTy::Bool)),
                Literal::Text(s) => Ok((format!("{s:?}.to_string()"), RustTy::Text)),
                Literal::Nil => Err(unsupported("nil_literal")),
            },
            Expr::Ref(name) => {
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
                    let (code, ty) = self.emit_expr(operand, false)?;
                    if ty != RustTy::Num {
                        return Err(unsupported("negate_non_num"));
                    }
                    Ok((format!("(-({code}))"), RustTy::Num))
                }
            },
            Expr::BinOp { op, left, right } => self.emit_binop(op, left, right),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let cond = self.emit_bool_cond(condition, false)?;
                let (t_code, t_ty) = self.emit_expr_hint(then_expr, owned, expected)?;
                let (e_code, e_ty) = self.emit_expr_hint(else_expr, owned, expected)?;
                let res_ty = if t_ty == RustTy::ListUnknown {
                    e_ty
                } else {
                    t_ty
                };
                Ok((
                    format!("(if {cond} {{ {t_code} }} else {{ {e_code} }})"),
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
                let mut codes = Vec::with_capacity(items.len());
                let mut elem_ty: Option<RustTy> = None;
                for item in items {
                    let (c, ty) = self.emit_expr(item, true)?;
                    if elem_ty.is_none() || elem_ty == Some(RustTy::ListUnknown) {
                        elem_ty = Some(ty);
                    }
                    codes.push(c);
                }
                let inner = elem_ty.unwrap_or(RustTy::Num);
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
            Expr::Call {
                function,
                args,
                unwrap,
            } => {
                if *unwrap != UnwrapMode::None {
                    return Err(unsupported("unwrap_operator"));
                }
                self.emit_call(function, args, expected)
            }
            Expr::Todo(msg) | Expr::Panic(msg) => {
                let (code, _) = self.emit_expr(msg, false)?;
                Ok((format!("panic!(\"{{}}\", {code})"), self.fn_ret.clone()))
            }
            Expr::Field { .. } => Err(unsupported("field_access")),
            Expr::Ok(_) | Expr::Err(_) => Err(unsupported("result_constructor")),
            Expr::Record { .. } | Expr::AnonRecord { .. } => Err(unsupported("record")),
            Expr::Match { .. } => Err(unsupported("match_expr")),
            Expr::NilCoalesce { .. } => Err(unsupported("nil_coalesce")),
            Expr::With { .. } => Err(unsupported("with_expr")),
            Expr::MakeClosure { .. } => Err(unsupported("closure")),
        }
    }

    fn emit_binop(
        &mut self,
        op: &BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<(String, RustTy), BackendError> {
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
                let (r_code, r_ty) = self.emit_expr(right, true)?;
                let res_ty = match l_ty {
                    RustTy::List(inner) => RustTy::List(inner),
                    RustTy::ListUnknown => RustTy::List(Box::new(r_ty)),
                    _ => return Err(unsupported("append_non_list")),
                };
                Ok((
                    format!("{{ let mut __v = {l_code}; __v.push({r_code}); __v }}"),
                    res_ty,
                ))
            }
            BinOp::Add => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                match (&l_ty, &r_ty) {
                    (RustTy::Num, RustTy::Num) => {
                        Ok((format!("(({l_code}) + ({r_code}))"), RustTy::Num))
                    }
                    (RustTy::Text, RustTy::Text) => Ok((
                        format!("format!(\"{{}}{{}}\", {l_code}, {r_code})"),
                        RustTy::Text,
                    )),
                    _ => Err(unsupported(format!("add:{l_ty:?}:{r_ty:?}"))),
                }
            }
            BinOp::Subtract => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                if l_ty != RustTy::Num || r_ty != RustTy::Num {
                    return Err(unsupported(format!("sub:{l_ty:?}:{r_ty:?}")));
                }
                Ok((format!("(({l_code}) - ({r_code}))"), RustTy::Num))
            }
            BinOp::Multiply => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                if l_ty != RustTy::Num || r_ty != RustTy::Num {
                    return Err(unsupported(format!("mul:{l_ty:?}:{r_ty:?}")));
                }
                Ok((format!("(({l_code}) * ({r_code}))"), RustTy::Num))
            }
            BinOp::Divide => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                if l_ty != RustTy::Num || r_ty != RustTy::Num {
                    return Err(unsupported(format!("div:{l_ty:?}:{r_ty:?}")));
                }
                if matches!(right, Expr::Literal(Literal::Number(c)) if *c != 0.0 && c.is_finite())
                {
                    Ok((format!("(({l_code}) / ({r_code}))"), RustTy::Num))
                } else {
                    Ok((format!("__ilo_div({l_code}, {r_code})"), RustTy::Num))
                }
            }
            BinOp::FloorDiv => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                if l_ty != RustTy::Num || r_ty != RustTy::Num {
                    return Err(unsupported(format!("fdiv:{l_ty:?}:{r_ty:?}")));
                }
                if matches!(right, Expr::Literal(Literal::Number(c)) if *c != 0.0 && c.is_finite())
                {
                    Ok((format!("(({l_code}) / ({r_code})).floor()"), RustTy::Num))
                } else {
                    Ok((format!("__ilo_fdiv({l_code}, {r_code})"), RustTy::Num))
                }
            }
            BinOp::Equals | BinOp::NotEquals => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                let compatible = l_ty == r_ty
                    || matches!(
                        (&l_ty, &r_ty),
                        (RustTy::List(_), RustTy::ListUnknown)
                            | (RustTy::ListUnknown, RustTy::List(_))
                    );
                if !compatible {
                    return Err(unsupported(format!("cmp:{l_ty:?}:{r_ty:?}")));
                }
                let sym = if matches!(op, BinOp::Equals) {
                    "=="
                } else {
                    "!="
                };
                Ok((format!("(({l_code}) {sym} ({r_code}))"), RustTy::Bool))
            }
            BinOp::GreaterThan | BinOp::LessThan | BinOp::GreaterOrEqual | BinOp::LessOrEqual => {
                let (l_code, l_ty) = self.emit_expr(left, false)?;
                let (r_code, r_ty) = self.emit_expr(right, false)?;
                if l_ty != r_ty || !matches!(l_ty, RustTy::Num | RustTy::Text) {
                    return Err(unsupported(format!("ord:{l_ty:?}:{r_ty:?}")));
                }
                let sym = match op {
                    BinOp::GreaterThan => ">",
                    BinOp::LessThan => "<",
                    BinOp::GreaterOrEqual => ">=",
                    BinOp::LessOrEqual => "<=",
                    _ => unreachable!(),
                };
                Ok((format!("(({l_code}) {sym} ({r_code}))"), RustTy::Bool))
            }
        }
    }

    fn emit_call(
        &mut self,
        function: &str,
        args: &[Expr],
        expected: Option<&RustTy>,
    ) -> Result<(String, RustTy), BackendError> {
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
                // Evaluate all arguments into temporaries before borrowing `__ilo_out`
                // so nested `/io` calls like `f (f 5)` never double-borrow `__ilo_out`.
                let mut lets = String::new();
                let mut call_args = vec!["__ilo_out".to_string()];
                for (arg, (_, pty)) in args.iter().zip(sig.params.iter()) {
                    let (code, _) = self.emit_expr_hint(arg, !pty.is_copy(), Some(pty))?;
                    let tmp = self.fresh_tmp("arg");
                    let ty_str = pty.rust_type_str()?;
                    let _ = write!(lets, "let {tmp}: {ty_str} = {code}; ");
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
                let (code, _) = self.emit_expr_hint(arg, !pty.is_copy(), Some(pty))?;
                emitted_args.push(code);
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
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).abs()"), RustTy::Num))
            }
            ("neg", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("(-({a}))"), RustTy::Num))
            }
            ("flr", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).floor()"), RustTy::Num))
            }
            ("cel", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).ceil()"), RustTy::Num))
            }
            ("rou", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).round()"), RustTy::Num))
            }
            ("sqrt", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).sqrt()"), RustTy::Num))
            }
            ("log", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).ln()"), RustTy::Num))
            }
            ("log10", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).log10()"), RustTy::Num))
            }
            ("log2", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).log2()"), RustTy::Num))
            }
            ("exp", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).exp()"), RustTy::Num))
            }
            ("sin", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).sin()"), RustTy::Num))
            }
            ("cos", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).cos()"), RustTy::Num))
            }
            ("tan", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).tan()"), RustTy::Num))
            }
            ("asin", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).asin()"), RustTy::Num))
            }
            ("acos", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).acos()"), RustTy::Num))
            }
            ("atan", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).atan()"), RustTy::Num))
            }
            ("atan2", 2) => {
                let (y, _) = self.emit_expr(&args[0], false)?;
                let (x, _) = self.emit_expr(&args[1], false)?;
                Ok((format!("({y}).atan2({x})"), RustTy::Num))
            }
            ("pow", 2) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                let (b, _) = self.emit_expr(&args[1], false)?;
                Ok((format!("({a}).powf({b})"), RustTy::Num))
            }
            ("mod", 2) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                let (b, _) = self.emit_expr(&args[1], false)?;
                Ok((format!("__ilo_mod({a}, {b})"), RustTy::Num))
            }
            ("min", 2) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                let (b, _) = self.emit_expr(&args[1], false)?;
                Ok((format!("({a}).min({b})"), RustTy::Num))
            }
            ("max", 2) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                let (b, _) = self.emit_expr(&args[1], false)?;
                Ok((format!("({a}).max({b})"), RustTy::Num))
            }
            ("clamp", 3) => {
                let (x, _) = self.emit_expr(&args[0], false)?;
                let (lo, _) = self.emit_expr(&args[1], false)?;
                let (hi, _) = self.emit_expr(&args[2], false)?;
                Ok((format!("__ilo_clamp({x}, {lo}, {hi})"), RustTy::Num))
            }
            ("within", 3) => {
                // Evaluate all 3 arguments eagerly to match Tree/VM/JIT/AOT call semantics.
                let (v, _) = self.emit_expr(&args[0], false)?;
                let (lo, _) = self.emit_expr(&args[1], false)?;
                let (hi, _) = self.emit_expr(&args[2], false)?;
                Ok((
                    format!(
                        "{{ let __w = ({v}); let __lo = ({lo}); let __hi = ({hi}); __w >= __lo && __w <= __hi }}"
                    ),
                    RustTy::Bool,
                ))
            }
            ("len", 1) => {
                let (a, ty) = self.emit_expr(&args[0], false)?;
                match ty {
                    RustTy::List(_) => Ok((format!("(({a}).len() as f64)"), RustTy::Num)),
                    RustTy::ListUnknown => {
                        // Do NOT pin a local `Ref` to `Vec<f64>` here — a subsequent
                        // push (e.g. `xs = += xs "hi"`) may constrain it to `Vec<String>`.
                        // Only pin standalone unconstrained expressions like `len []`.
                        if matches!(&args[0], Expr::Ref(_)) {
                            Ok((format!("(({a}).len() as f64)"), RustTy::Num))
                        } else {
                            Ok((
                                format!("{{ let __l: Vec<f64> = ({a}); __l.len() as f64 }}"),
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
            ("prnt", 1) => {
                // Evaluate argument into a temporary before borrowing `__ilo_out`
                // so nested calls like `prnt (prnt 5)` compile cleanly. Propagate
                // `expected` so `f>L t /io;prnt []` preserves `Vec<String>`.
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
                } else {
                    Ok((
                        format!("{{ let {tmp} = ({a}); __ilo_prnt(__ilo_out, {tmp}) }}"),
                        ty,
                    ))
                }
            }
            ("prnt-u32-le", 1) => {
                let num_list = RustTy::List(Box::new(RustTy::Num));
                let (a, ty) = self.emit_expr_hint(&args[0], false, Some(&num_list))?;
                if !matches!(ty, RustTy::List(ref inner) if **inner == RustTy::Num)
                    && ty != RustTy::ListUnknown
                {
                    return Err(unsupported("prnt_u32_le_non_num_list"));
                }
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
            ("str", 1) => {
                let (a, _) = self.emit_expr(&args[0], false)?;
                Ok((format!("({a}).ilo_fmt()"), RustTy::Text))
            }
            _ => Err(unsupported(format!("builtin:{function}"))),
        }
    }
}

//! `ilo-clear` ↔ `ilo-dense` bijective dual-view surface syntax (Phase 3A experiment).
//!
//! Maps 1:1 to and from the exact canonical `ast::Program` (and identical BLAKE3
//! canonical dense hash):
//! - Zero-alias single canonical builtin names (`print` ↔ `prnt`, `split` ↔ `spl`,
//!   `math_e` ↔ `e` eliminating the `e` constant collision, etc.)
//! - High-prior Rust/TypeScript-like surface (`fn`, `let`, `if`/`else`, `for`,
//!   `while`, `match`, `return`, standard infix operators, `|x| expr` lambdas)
//! - Lossless 1:1 round-trip `format_clear` ↔ `parse_clear` across all `ast::Program`
//!   declarations, statements, expressions, types, patterns, and tests.

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::ast::*;
use crate::codegen::fmt::{self, FmtMode};

// ── Bijective 1:1 Builtin Table (zero aliases) ───────────────────────────────

/// Strictly bijective `(clear_name, dense_name)` pairs.
/// No two entries share a clear name or dense name, and none collide with
/// standard user identifiers in `examples/*.@`.
pub const CLEAR_BUILTINS: &[(&str, &str)] = &[
    ("print", "prnt"),
    ("format", "fmt"),
    ("split", "spl"),
    ("join", "cat"),
    ("trim", "trm"),
    ("upper", "upr"),
    ("lower", "lwr"),
    ("contains", "has"),
    ("filter", "flt"),
    ("fold", "fld"),
    ("sort", "srt"),
    ("rsort", "rsrt"),
    ("reverse", "rev"),
    ("unique", "unq"),
    ("slice", "slc"),
    ("parse_num", "num"),
    ("to_str", "str"),
    ("read_file", "rd"),
    ("read_lines", "rdl"),
    ("write_file", "wr"),
    ("write_lines", "wrl"),
    ("map_new", "mmap"),
    ("map_get", "mget"),
    ("map_get_or", "mget-or"),
    ("map_set", "mset"),
    ("map_has", "mhas"),
    ("map_del", "mdel"),
    ("map_keys", "mkeys"),
    ("map_vals", "mvals"),
    ("map_pairs", "mpairs"),
    ("json_parse", "jpar"),
    ("json_list", "jpar-list"),
    ("json_path", "jpth"),
    ("json_keys", "jkeys"),
    ("unwrap_or", "default-on-err"),
    ("math_e", "e"),
    ("math_pi", "pi"),
    ("math_tau", "tau"),
    ("round_dp", "rou"),
    ("floor_num", "flr"),
    ("ceil_num", "cel"),
    ("regex_match", "rgx"),
    ("regex_all", "rgxall"),
    ("regex_sub", "rgxsub"),
    ("group_by", "grp"),
    ("flat_list", "flat"),
    ("avg_list", "avg"),
    ("env_get", "env"),
    ("env_or", "env-or"),
    ("env_all", "env-all"),
];

/// Reserved keywords in `ilo-clear`.
const CLEAR_KEYWORDS: &[&str] = &[
    "fn",
    "let",
    "if",
    "else",
    "guard",
    "for",
    "in",
    "by",
    "while",
    "match",
    "return",
    "break",
    "continue",
    "defer",
    "errdefer",
    "record",
    "enum",
    "alias",
    "use",
    "tool",
    "test",
    "expect",
    "expect_err",
    "true",
    "false",
    "nil",
    "Ok",
    "Err",
    "todo",
    "panic",
    "with",
    "requires",
    "ensures",
    "policy",
    "timeout",
    "retry",
    "lazy",
    "reexport",
    "as",
    "pragma",
    "closure",
];

fn dense_builtin_to_clear(name: &str) -> Option<&'static str> {
    CLEAR_BUILTINS
        .iter()
        .find(|(_, d)| *d == name)
        .map(|(c, _)| *c)
}

fn clear_builtin_to_dense(name: &str) -> Option<&'static str> {
    CLEAR_BUILTINS
        .iter()
        .find(|(c, _)| *c == name)
        .map(|(_, d)| *d)
}

/// Convert a dense identifier into a lossless `ilo-clear` identifier.
///
/// Rules:
/// - Synthetic lifted names (`__...`) stay verbatim.
/// - Names that contain `_` already, contain non-ident chars (like `?` suffix on
///   predicates), match a clear keyword, or collide with a clear builtin name
///   are escaped with backticks `` `raw` `` for 100% bijection!
/// - Normal lowercase hyphenated identifiers (`foo-bar`) map cleanly to `foo_bar`.
fn dense_ident_to_clear(name: &str, is_callee: bool) -> String {
    if is_callee && let Some(clear_name) = dense_builtin_to_clear(name) {
        return clear_name.to_string();
    }
    if name == "e" && !is_callee {
        // Note: `e` as variable ref vs `math_e` constant; if used as a local
        // variable `e`, backtick only if ambiguous — wait: in `.@`, `e` as a
        // Ref could be a user param `e` OR Euler's constant! Keep `e` as `` `e` ``
        // only if needed? No: `e` parses back to `Ref("e")` directly!
        // In clear-spec we teach `math_e` -> `Ref("e")` (and `e` -> `Ref("e")`)
        // so BOTH work without collision, and `e` can be a normal variable in clear!
    }
    if name.starts_with("__") {
        return name.to_string();
    }
    if name.contains('_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        || name
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_digit() || c == '-')
    {
        return format!("`{name}`");
    }
    let mapped = name.replace('-', "_");
    if CLEAR_KEYWORDS.contains(&mapped.as_str())
        || (is_callee
            && (clear_builtin_to_dense(&mapped).is_some()
                || matches!(
                    mapped.as_str(),
                    "sort_by" | "replace" | "starts_with" | "floor" | "ceil" | "round"
                )))
        || (!is_callee && matches!(mapped.as_str(), "math_e" | "math_pi" | "math_tau"))
    {
        return format!("`{name}`");
    }
    mapped
}

fn dense_type_name_to_clear(name: &str) -> String {
    let base = dense_ident_to_clear(name, false);
    if matches!(
        base.as_str(),
        "num"
            | "n"
            | "text"
            | "str"
            | "string"
            | "t"
            | "bool"
            | "b"
            | "any"
            | "u32"
            | "u64"
            | "i64"
            | "Option"
            | "O"
            | "List"
            | "L"
            | "Map"
            | "M"
            | "Result"
            | "R"
            | "Fn"
            | "F"
    ) {
        return format!("`{name}`");
    }
    base
}

fn clear_ident_to_dense(ident: &str, is_raw: bool, is_callee: bool) -> String {
    if is_raw {
        return ident.to_string();
    }
    if is_callee && let Some(dense_name) = clear_builtin_to_dense(ident) {
        return dense_name.to_string();
    }
    if !is_callee {
        match ident {
            "math_e" => return "e".to_string(),
            "math_pi" => return "pi".to_string(),
            "math_tau" => return "tau".to_string(),
            _ => {}
        }
    }
    if ident.starts_with("__") {
        return ident.to_string();
    }
    ident.replace('_', "-")
}

/// Compute BLAKE3 hash of canonical dense formatting of an AST.
pub fn canonical_dense_blake3(program: &Program) -> String {
    let dense = fmt::format(program, FmtMode::Dense);
    blake3::hash(dense.as_bytes()).to_hex().to_string()
}

// ── Emitter: `ast::Program` -> `ilo-clear` ────────────────────────────────────

/// Format a canonical AST into `ilo-clear`, failing with `ILO-P103` if AST depth exceeds `CLEAR_MAX_AST_DEPTH`.
pub fn try_format_clear(program: &Program) -> Result<String, String> {
    EMIT_OVERFLOW.with(|f| f.set(false));
    let out = format_clear(program);
    if EMIT_OVERFLOW.with(|f| f.get()) {
        return Err(format!(
            "ILO-P103: AST nesting depth exceeded maximum ({CLEAR_MAX_AST_DEPTH}) while formatting"
        ));
    }
    Ok(out)
}

pub fn format_clear(program: &Program) -> String {
    let mut out = String::new();
    let decls: Vec<&Decl> = program
        .declarations
        .iter()
        .filter(|d| !matches!(d, Decl::Error { .. }))
        .collect();
    for (i, d) in decls.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        emit_decl(&mut out, d);
    }
    out.push('\n');
    out
}

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn emit_literal(out: &mut String, lit: &Literal) {
    match lit {
        Literal::Number(n) => {
            if n.is_finite() && *n == (*n as i64) as f64 && !n.is_sign_negative()
                || (*n == (*n as i64) as f64 && *n != 0.0)
            {
                let _ = write!(out, "{}", *n as i64);
            } else {
                let _ = write!(out, "{n}");
            }
        }
        Literal::Text(s) => out.push_str(&escape_str(s)),
        Literal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Literal::Nil => out.push_str("nil"),
    }
}

fn emit_type(out: &mut String, ty: &Type) {
    let depth = EMIT_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        cur
    });
    if depth >= CLEAR_MAX_AST_DEPTH {
        EMIT_DEPTH.with(|d| d.set(depth));
        EMIT_OVERFLOW.with(|f| f.set(true));
        return;
    }
    emit_type_inner(out, ty);
    EMIT_DEPTH.with(|d| d.set(depth));
}

fn emit_type_inner(out: &mut String, ty: &Type) {
    match ty {
        Type::Number => out.push_str("num"),
        Type::Text => out.push_str("text"),
        Type::Bool => out.push_str("bool"),
        Type::Any => out.push_str("any"),
        Type::U32 => out.push_str("u32"),
        Type::U64 => out.push_str("u64"),
        Type::I64 => out.push_str("i64"),
        Type::Optional(inner) => {
            out.push_str("Option<");
            emit_type(out, inner);
            out.push('>');
        }
        Type::List(inner) => {
            out.push_str("List<");
            emit_type(out, inner);
            out.push('>');
        }
        Type::Map(k, v) => {
            out.push_str("Map<");
            emit_type(out, k);
            out.push_str(", ");
            emit_type(out, v);
            out.push('>');
        }
        Type::Result(ok, err) => {
            out.push_str("Result<");
            emit_type(out, ok);
            out.push_str(", ");
            emit_type(out, err);
            out.push('>');
        }
        Type::Sum(variants) => {
            out.push_str("Sum<");
            for (i, v) in variants.iter().enumerate() {
                if i > 0 {
                    out.push_str(" | ");
                }
                out.push_str(&dense_ident_to_clear(v, false));
            }
            out.push('>');
        }
        Type::Fn(params, ret) => {
            out.push_str("Fn(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_type(out, p);
            }
            out.push_str(") -> ");
            emit_type(out, ret);
        }
        Type::Named(n) => out.push_str(&dense_type_name_to_clear(n)),
    }
}

fn emit_type_params(out: &mut String, tps: &[(String, Bound)]) {
    if tps.is_empty() {
        return;
    }
    out.push('<');
    for (i, (name, bound)) in tps.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&dense_ident_to_clear(name, false));
        if *bound != Bound::Any {
            let _ = write!(out, ": {bound}");
        }
    }
    out.push('>');
}

fn emit_decl(out: &mut String, decl: &Decl) {
    match decl {
        Decl::VersionPragma { version, .. } => {
            let _ = write!(out, "pragma {version};");
        }
        Decl::Const { bindings, .. } => {
            out.push_str("val ");
            for (i, (k, v)) in bindings.iter().enumerate() {
                if i > 0 {
                    out.push(';');
                }
                out.push_str(&dense_ident_to_clear(k, false));
                out.push('=');
                emit_literal(out, v);
            }
            out.push(';');
        }
        Decl::Use {
            path,
            only,
            alias,
            predicate,
            alt_path,
            reexport,
            lazy,
            ..
        } => {
            out.push_str("use ");
            if *reexport {
                out.push_str("reexport ");
            }
            if *lazy {
                out.push_str("lazy ");
            }
            if let Some(pred) = predicate {
                let pname = match pred {
                    UsePredicate::Wasm => "wasm",
                    UsePredicate::Native => "native",
                    UsePredicate::Test => "test",
                };
                let _ = write!(out, "?{pname} {}", escape_str(path));
                if let Some(alt) = alt_path {
                    let _ = write!(out, " : {}", escape_str(alt));
                }
            } else {
                out.push_str(&escape_str(path));
                if let Some(al) = alias {
                    let _ = write!(out, " as {}", dense_ident_to_clear(al, false));
                }
                if let Some(names) = only {
                    out.push_str(" [");
                    for (i, n) in names.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(&dense_ident_to_clear(n, false));
                    }
                    out.push(']');
                }
            }
            out.push(';');
        }
        Decl::Alias { name, target, .. } => {
            let _ = write!(out, "alias {} = ", dense_ident_to_clear(name, false));
            emit_type(out, target);
            out.push(';');
        }
        Decl::TypeDef { name, fields, .. } => {
            let _ = write!(out, "record {} {{ ", dense_ident_to_clear(name, false));
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", dense_ident_to_clear(&f.name, false));
                emit_type(out, &f.ty);
            }
            out.push_str(" }");
        }
        Decl::SumType {
            name,
            type_params,
            variants,
            ..
        } => {
            let _ = write!(out, "enum {}", dense_ident_to_clear(name, false));
            emit_type_params(out, type_params);
            out.push_str(" { ");
            for (i, v) in variants.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&dense_ident_to_clear(&v.name, false));
                if let Some(ref payload) = v.payload {
                    out.push('(');
                    emit_type(out, payload);
                    out.push(')');
                }
            }
            out.push_str(" }");
        }
        Decl::Tool {
            name,
            description,
            params,
            return_type,
            timeout,
            retry,
            policy,
            ..
        } => {
            let _ = write!(
                out,
                "tool {} {} (",
                dense_ident_to_clear(name, false),
                escape_str(description)
            );
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", dense_ident_to_clear(&p.name, false));
                emit_type(out, &p.ty);
            }
            out.push_str(") -> ");
            emit_type(out, return_type);
            if let Some(t) = timeout {
                let _ = write!(out, " timeout {t}");
            }
            if let Some(r) = retry {
                let _ = write!(out, " retry {r}");
            }
            if let Some(pol) = policy {
                out.push_str(" policy { ");
                let mut first = true;
                if let Some(ref d) = pol.domain {
                    let _ = write!(out, "domain: {}", escape_str(d));
                    first = false;
                }
                if let Some(tok) = pol.tokens {
                    if !first {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "tokens: {tok}");
                    first = false;
                }
                if let Some(rate) = pol.rate {
                    if !first {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "rate: {rate}");
                }
                out.push_str(" }");
            }
            out.push(';');
        }
        Decl::Test {
            fn_name,
            assertions,
            ..
        } => {
            let _ = writeln!(out, "test {} {{", dense_ident_to_clear(fn_name, false));
            for a in assertions {
                out.push_str("  ");
                match a {
                    TestAssertion::Ok {
                        fn_name,
                        args,
                        expected,
                        ..
                    } => {
                        let _ = write!(out, "expect {}(", dense_ident_to_clear(fn_name, true));
                        for (i, arg) in args.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            emit_literal(out, arg);
                        }
                        out.push_str(") == ");
                        emit_literal(out, expected);
                        out.push_str(";\n");
                    }
                    TestAssertion::Err {
                        fn_name,
                        args,
                        expected_err,
                        ..
                    } => {
                        let _ = write!(out, "expect_err {}(", dense_ident_to_clear(fn_name, true));
                        for (i, arg) in args.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            emit_literal(out, arg);
                        }
                        out.push_str(") == ");
                        emit_literal(out, expected_err);
                        out.push_str(";\n");
                    }
                }
            }
            out.push('}');
        }
        Decl::Function {
            name,
            type_params,
            params,
            return_type,
            effect_set,
            effect_sigils,
            precondition,
            postcondition,
            body,
            ..
        } => {
            let _ = write!(out, "fn {}", dense_ident_to_clear(name, false));
            emit_type_params(out, type_params);
            out.push('(');
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", dense_ident_to_clear(&p.name, false));
                emit_type(out, &p.ty);
            }
            out.push_str(") -> ");
            emit_type(out, return_type);
            if let Some(effs) = effect_set {
                out.push_str(" ^");
                for (i, e) in effs.iter().enumerate() {
                    if i > 0 {
                        out.push('|');
                    }
                    out.push_str(&dense_ident_to_clear(e, false));
                }
            }
            for sigil in effect_sigils {
                let _ = write!(out, " {sigil}");
            }
            if let Some(req) = precondition {
                out.push_str(" requires ");
                emit_expr(out, req);
            }
            if let Some(ens) = postcondition {
                out.push_str(" ensures ");
                emit_expr(out, ens);
            }
            out.push_str(" {\n");
            emit_stmts(out, body, 1);
            out.push('}');
        }
        Decl::Error { .. } => {}
    }
}

fn emit_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn emit_stmts(out: &mut String, stmts: &[Spanned<Stmt>], depth: usize) {
    for s in stmts {
        emit_stmt(out, &s.node, depth);
    }
}

fn emit_stmt(out: &mut String, stmt: &Stmt, depth: usize) {
    emit_indent(out, depth);
    match stmt {
        Stmt::Let { name, value } => {
            let _ = write!(out, "let {} = ", dense_ident_to_clear(name, false));
            emit_expr(out, value);
            out.push_str(";\n");
        }
        Stmt::Destructure { bindings, value } => {
            out.push_str("let { ");
            for (i, b) in bindings.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&dense_ident_to_clear(b, false));
            }
            out.push_str(" } = ");
            emit_expr(out, value);
            out.push_str(";\n");
        }
        Stmt::Guard {
            condition,
            negated,
            body,
            else_body,
            braceless,
        } => {
            if *braceless {
                out.push_str("guard ");
            } else {
                out.push_str("if ");
            }
            if *negated {
                out.push_str("!(");
                emit_expr(out, condition);
                out.push(')');
            } else {
                emit_expr(out, condition);
            }
            out.push_str(" {\n");
            emit_stmts(out, body, depth + 1);
            emit_indent(out, depth);
            out.push('}');
            if let Some(eb) = else_body {
                out.push_str(" else {\n");
                emit_stmts(out, eb, depth + 1);
                emit_indent(out, depth);
                out.push('}');
            }
            out.push('\n');
        }
        Stmt::Match { subject, arms } => {
            out.push_str("match ");
            if let Some(subj) = subject {
                emit_expr(out, subj);
                out.push(' ');
            }
            out.push_str("{\n");
            for arm in arms {
                emit_indent(out, depth + 1);
                emit_pattern(out, &arm.pattern);
                out.push_str(" => {\n");
                emit_stmts(out, &arm.body, depth + 2);
                emit_indent(out, depth + 1);
                out.push_str("}\n");
            }
            emit_indent(out, depth);
            out.push_str("}\n");
        }
        Stmt::ForEach {
            binding,
            collection,
            body,
        } => {
            let _ = write!(out, "for {} in ", dense_ident_to_clear(binding, false));
            emit_expr(out, collection);
            out.push_str(" {\n");
            emit_stmts(out, body, depth + 1);
            emit_indent(out, depth);
            out.push_str("}\n");
        }
        Stmt::ForRange {
            binding,
            start,
            end,
            step,
            body,
        } => {
            let _ = write!(out, "for {} in ", dense_ident_to_clear(binding, false));
            emit_expr(out, start);
            out.push_str("..");
            emit_expr(out, end);
            if let Some(st) = step {
                out.push_str(" by ");
                emit_expr(out, st);
            }
            out.push_str(" {\n");
            emit_stmts(out, body, depth + 1);
            emit_indent(out, depth);
            out.push_str("}\n");
        }
        Stmt::While { condition, body } => {
            out.push_str("while ");
            emit_expr(out, condition);
            out.push_str(" {\n");
            emit_stmts(out, body, depth + 1);
            emit_indent(out, depth);
            out.push_str("}\n");
        }
        Stmt::Return(e) => {
            out.push_str("return ");
            emit_expr(out, e);
            out.push_str(";\n");
        }
        Stmt::Break(None) => out.push_str("break;\n"),
        Stmt::Break(Some(e)) => {
            out.push_str("break ");
            emit_expr(out, e);
            out.push_str(";\n");
        }
        Stmt::Continue => out.push_str("continue;\n"),
        Stmt::Defer { expr, kind } => {
            match kind {
                DeferKind::Always => out.push_str("defer "),
                DeferKind::OnError => out.push_str("errdefer "),
            }
            emit_expr(out, expr);
            out.push_str(";\n");
        }
        Stmt::Expr(e) => {
            emit_expr(out, e);
            out.push_str(";\n");
        }
    }
}

fn emit_pattern(out: &mut String, pat: &Pattern) {
    match pat {
        Pattern::Err(name) => {
            let _ = write!(out, "Err({})", dense_ident_to_clear(name, false));
        }
        Pattern::Ok(name) => {
            let _ = write!(out, "Ok({})", dense_ident_to_clear(name, false));
        }
        Pattern::Literal(l) => emit_literal(out, l),
        Pattern::Wildcard => out.push('_'),
        Pattern::TypeIs { ty, binding } => {
            out.push_str("is ");
            emit_type(out, ty);
            let _ = write!(out, " {}", dense_ident_to_clear(binding, false));
        }
        Pattern::Variant { tag, binding } => {
            out.push_str(&dense_ident_to_clear(tag, false));
            if let Some(b) = binding {
                let _ = write!(out, "({})", dense_ident_to_clear(b, false));
            }
        }
        Pattern::Or(pats) => {
            for (i, p) in pats.iter().enumerate() {
                if i > 0 {
                    out.push_str(" | ");
                }
                emit_pattern(out, p);
            }
        }
    }
}

fn emit_field_name(out: &mut String, field: &str) {
    // Field names may contain uppercase or underscores (e.g. JSON `URL_count`).
    // Keep verbatim if valid identifier; backtick if hyphenated or keyword.
    if !field.is_empty()
        && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !field.chars().next().unwrap().is_ascii_digit()
        && !CLEAR_KEYWORDS.contains(&field)
    {
        out.push_str(field);
    } else {
        let _ = write!(out, "`{field}`");
    }
}

const CLEAR_MAX_AST_DEPTH: usize = 256;

std::thread_local! {
    static EMIT_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EMIT_OVERFLOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn emit_expr(out: &mut String, expr: &Expr) {
    let depth = EMIT_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        cur
    });
    if depth >= CLEAR_MAX_AST_DEPTH {
        EMIT_DEPTH.with(|d| d.set(depth));
        EMIT_OVERFLOW.with(|f| f.set(true));
        return;
    }
    emit_expr_inner(out, expr);
    EMIT_DEPTH.with(|d| d.set(depth));
}

fn emit_expr_inner(out: &mut String, expr: &Expr) {
    match expr {
        Expr::Literal(l) => emit_literal(out, l),
        Expr::Ref(name) => out.push_str(&dense_ident_to_clear(name, false)),
        Expr::Field {
            object,
            field,
            safe,
        } => {
            emit_expr_atom(out, object);
            out.push_str(if *safe { ".?" } else { "." });
            emit_field_name(out, field);
        }
        Expr::Index {
            object,
            index,
            safe,
        } => {
            emit_expr_atom(out, object);
            let _ = write!(out, "{}{}", if *safe { ".?" } else { "." }, index);
        }
        Expr::Call {
            function,
            args,
            unwrap,
        } => {
            out.push_str(&dense_ident_to_clear(function, true));
            match unwrap {
                UnwrapMode::None => {}
                UnwrapMode::Propagate => out.push('!'),
                UnwrapMode::Panic => out.push_str("!!"),
                UnwrapMode::PipePropagate => out.push_str("!>"),
            }
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a);
            }
            out.push(')');
        }
        Expr::BinOp { op, left, right } => {
            out.push('(');
            emit_expr(out, left);
            let op_s = match op {
                BinOp::Add => " + ",
                BinOp::Subtract => " - ",
                BinOp::Multiply => " * ",
                BinOp::Divide => " / ",
                BinOp::FloorDiv => " div ",
                BinOp::Equals => " == ",
                BinOp::NotEquals => " != ",
                BinOp::GreaterThan => " > ",
                BinOp::LessThan => " < ",
                BinOp::GreaterOrEqual => " >= ",
                BinOp::LessOrEqual => " <= ",
                BinOp::And => " && ",
                BinOp::Or => " || ",
                BinOp::Append => " += ",
            };
            out.push_str(op_s);
            emit_expr(out, right);
            out.push(')');
        }
        Expr::UnaryOp { op, operand } => match op {
            UnaryOp::Not => {
                out.push('!');
                if matches!(operand.as_ref(), Expr::UnaryOp { .. }) {
                    out.push('(');
                    emit_expr(out, operand);
                    out.push(')');
                } else {
                    emit_expr_atom(out, operand);
                }
            }
            UnaryOp::Negate => {
                out.push('-');
                if matches!(
                    operand.as_ref(),
                    Expr::Literal(Literal::Number(_)) | Expr::UnaryOp { .. }
                ) {
                    out.push('(');
                    emit_expr(out, operand);
                    out.push(')');
                } else {
                    emit_expr_atom(out, operand);
                }
            }
        },
        Expr::Ok(inner) => {
            out.push_str("Ok(");
            emit_expr(out, inner);
            out.push(')');
        }
        Expr::Err(inner) => {
            out.push_str("Err(");
            emit_expr(out, inner);
            out.push(')');
        }
        Expr::List(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, it);
            }
            out.push(']');
        }
        Expr::Record { type_name, fields } => {
            let _ = write!(out, "{} {{ ", dense_ident_to_clear(type_name, false));
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_field_name(out, k);
                out.push_str(": ");
                emit_expr(out, v);
            }
            out.push_str(" }");
        }
        Expr::AnonRecord { fields } => {
            out.push_str("#{ ");
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_field_name(out, k);
                out.push_str(": ");
                emit_expr(out, v);
            }
            out.push_str(" }");
        }
        Expr::Match { subject, arms } => {
            out.push_str("match ");
            if let Some(subj) = subject {
                emit_expr(out, subj);
                out.push(' ');
            }
            out.push_str("{ ");
            for (i, arm) in arms.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_pattern(out, &arm.pattern);
                out.push_str(" => { ");
                for s in &arm.body {
                    emit_stmt(out, &s.node, 0);
                }
                out.push_str(" }");
            }
            out.push_str(" }");
        }
        Expr::NilCoalesce { value, default } => {
            out.push('(');
            emit_expr(out, value);
            out.push_str(" ?? ");
            emit_expr(out, default);
            out.push(')');
        }
        Expr::With { object, updates } => {
            out.push('(');
            emit_expr(out, object);
            out.push_str(" with { ");
            for (i, (k, v)) in updates.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_field_name(out, k);
                out.push_str(": ");
                emit_expr(out, v);
            }
            out.push_str(" })");
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            out.push_str("(if ");
            emit_expr(out, condition);
            out.push_str(" { ");
            emit_expr(out, then_expr);
            out.push_str(" } else { ");
            emit_expr(out, else_expr);
            out.push_str(" })");
        }
        Expr::MakeClosure { fn_name, captures } => {
            let _ = write!(out, "closure({}", dense_ident_to_clear(fn_name, false));
            for c in captures {
                out.push_str(", ");
                emit_expr(out, c);
            }
            out.push(')');
        }
        Expr::Todo(inner) => {
            out.push_str("todo(");
            emit_expr(out, inner);
            out.push(')');
        }
        Expr::Panic(inner) => {
            out.push_str("panic(");
            emit_expr(out, inner);
            out.push(')');
        }
    }
}

fn emit_expr_atom(out: &mut String, expr: &Expr) {
    match expr {
        Expr::Literal(_)
        | Expr::Ref(_)
        | Expr::Call { .. }
        | Expr::List(_)
        | Expr::Field { .. }
        | Expr::Index { .. }
        | Expr::Ok(_)
        | Expr::Err(_) => emit_expr(out, expr),
        _ => {
            out.push('(');
            emit_expr(out, expr);
            out.push(')');
        }
    }
}

// ── Lexer for `ilo-clear` ─────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum CTok {
    Ident(String),
    RawIdent(String), // backtick-escaped exact dense name
    Number(f64),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    HashBrace, // #{
    Comma,
    Colon,
    Semi,
    Dot,
    DotQ,     // .?
    DotDot,   // ..
    Arrow,    // ->
    FatArrow, // =>
    Plus,
    PlusEq, // +=
    Minus,
    Star,
    Slash,
    Percent,
    Eq,   // =
    EqEq, // ==
    Neq,  // !=
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,   // &&
    OrOr,     // ||
    Pipe,     // |
    Bang,     // !
    BangBang, // !!
    BangGt,   // !>
    QQ,       // ??
    Question, // ?
    Caret,    // ^
    Eof,
}

fn lex_clear(src: &str) -> Result<Vec<(CTok, usize)>, String> {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments: `//` or `--` to end of line
        if (c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/')
            || (c == '-' && i + 1 < bytes.len() && bytes[i + 1] == b'-')
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        match c {
            '(' => {
                out.push((CTok::LParen, start));
                i += 1;
            }
            ')' => {
                out.push((CTok::RParen, start));
                i += 1;
            }
            '{' => {
                out.push((CTok::LBrace, start));
                i += 1;
            }
            '}' => {
                out.push((CTok::RBrace, start));
                i += 1;
            }
            '[' => {
                out.push((CTok::LBracket, start));
                i += 1;
            }
            ']' => {
                out.push((CTok::RBracket, start));
                i += 1;
            }
            ',' => {
                out.push((CTok::Comma, start));
                i += 1;
            }
            ':' => {
                out.push((CTok::Colon, start));
                i += 1;
            }
            ';' => {
                out.push((CTok::Semi, start));
                i += 1;
            }
            '*' => {
                out.push((CTok::Star, start));
                i += 1;
            }
            '/' => {
                out.push((CTok::Slash, start));
                i += 1;
            }
            '%' => {
                out.push((CTok::Percent, start));
                i += 1;
            }
            '^' => {
                out.push((CTok::Caret, start));
                i += 1;
            }
            '#' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                out.push((CTok::HashBrace, start));
                i += 2;
            }
            '.' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                    out.push((CTok::DotDot, start));
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'?' {
                    out.push((CTok::DotQ, start));
                    i += 2;
                } else {
                    out.push((CTok::Dot, start));
                    i += 1;
                }
            }
            '+' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push((CTok::PlusEq, start));
                    i += 2;
                } else {
                    out.push((CTok::Plus, start));
                    i += 1;
                }
            }
            '-' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    out.push((CTok::Arrow, start));
                    i += 2;
                } else {
                    out.push((CTok::Minus, start));
                    i += 1;
                }
            }
            '=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push((CTok::EqEq, start));
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    out.push((CTok::FatArrow, start));
                    i += 2;
                } else {
                    out.push((CTok::Eq, start));
                    i += 1;
                }
            }
            '!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push((CTok::Neq, start));
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'!' {
                    out.push((CTok::BangBang, start));
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    out.push((CTok::BangGt, start));
                    i += 2;
                } else {
                    out.push((CTok::Bang, start));
                    i += 1;
                }
            }
            '<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push((CTok::Le, start));
                    i += 2;
                } else {
                    out.push((CTok::Lt, start));
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push((CTok::Ge, start));
                    i += 2;
                } else {
                    out.push((CTok::Gt, start));
                    i += 1;
                }
            }
            '&' if i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                out.push((CTok::AndAnd, start));
                i += 2;
            }
            '|' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    out.push((CTok::OrOr, start));
                    i += 2;
                } else {
                    out.push((CTok::Pipe, start));
                    i += 1;
                }
            }
            '?' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'?' {
                    out.push((CTok::QQ, start));
                    i += 2;
                } else {
                    out.push((CTok::Question, start));
                    i += 1;
                }
            }
            '`' => {
                i += 1;
                let s0 = i;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(format!("unterminated backtick identifier at byte {start}"));
                }
                out.push((CTok::RawIdent(src[s0..i].to_string()), start));
                i += 1;
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    if ch == '"' {
                        closed = true;
                        break;
                    }
                    if ch == '\\' && i < bytes.len() {
                        let esc = src[i..].chars().next().unwrap();
                        i += esc.len_utf8();
                        match esc {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => {
                                s.push('\\');
                                s.push(other);
                            }
                        }
                    } else {
                        s.push(ch);
                    }
                }
                if !closed {
                    return Err(format!("unterminated string literal at byte {start}"));
                }
                out.push((CTok::Str(s), start));
            }
            d if d.is_ascii_digit() => {
                let after_dot = matches!(out.last().map(|(t, _)| t), Some(CTok::Dot | CTok::DotQ));
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
                if !after_dot
                    && i + 1 < bytes.len()
                    && bytes[i] == b'.'
                    && bytes[i + 1].is_ascii_digit()
                {
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                        i += 1;
                    }
                }
                if !after_dot && i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    let save = i;
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i].is_ascii_digit() {
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    } else {
                        i = save;
                    }
                }
                let raw = src[start..i].replace('_', "");
                let num: f64 = raw
                    .parse()
                    .map_err(|_| format!("invalid number '{raw}' at byte {start}"))?;
                out.push((CTok::Number(num), start));
            }
            a if a.is_ascii_alphabetic() || a == '_' => {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push((CTok::Ident(src[start..i].to_string()), start));
            }
            other => {
                return Err(format!("unexpected character '{other}' at byte {start}"));
            }
        }
    }
    out.push((CTok::Eof, bytes.len()));
    Ok(out)
}

// ── Parser: `ilo-clear` -> `ast::Program` ─────────────────────────────────────

struct ClearParser {
    toks: Vec<(CTok, usize)>,
    pos: usize,
    lifted_lambdas: Vec<Decl>,
    lambda_counter: usize,
    /// Names currently bound in scope (params + lets + loop vars) for lambda capture detection.
    scopes: Vec<HashSet<String>>,
    /// Known top-level declared type names (for distinguishing `RecordName { ... }` from `ident {`).
    type_names: HashSet<String>,
    /// Top-level `fn`/`tool` names declared in this file so free-call sugar never shadows user functions.
    defined_fns: HashSet<String>,
    /// Name of the single-eval Unicode-safe `starts_with` helper function if lifted.
    sw_helper_name: Option<String>,
    /// Current AST recursion depth (guarded against stack overflow at `CLEAR_MAX_AST_DEPTH`).
    depth: usize,
}

impl ClearParser {
    fn enter_depth(&mut self) -> Result<(), String> {
        if self.depth >= CLEAR_MAX_AST_DEPTH {
            return Err(format!(
                "ILO-P103: AST nesting depth exceeded maximum ({CLEAR_MAX_AST_DEPTH})"
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn desugar_starts_with(&mut self, subject: Expr, prefix: Expr) -> Expr {
        if let Expr::Literal(Literal::Text(ref s)) = prefix {
            let head = Expr::Call {
                function: "slc".to_string(),
                args: vec![
                    subject,
                    Expr::Literal(Literal::Number(0.0)),
                    Expr::Literal(Literal::Number(s.chars().count() as f64)),
                ],
                unwrap: UnwrapMode::None,
            };
            return Expr::BinOp {
                op: BinOp::Equals,
                left: Box::new(head),
                right: Box::new(prefix),
            };
        }
        let helper_name = if let Some(ref name) = self.sw_helper_name {
            name.clone()
        } else {
            let mut candidate = "ilo-sw-helper".to_string();
            let mut suffix = 1usize;
            while self.defined_fns.contains(&candidate) {
                candidate = format!("ilo-sw-helper-{suffix}");
                suffix += 1;
            }
            let pre_chars = Expr::Call {
                function: "chars".to_string(),
                args: vec![Expr::Ref("p".to_string())],
                unwrap: UnwrapMode::None,
            };
            let pre_char_len = Expr::Call {
                function: "len".to_string(),
                args: vec![pre_chars],
                unwrap: UnwrapMode::None,
            };
            let head = Expr::Call {
                function: "slc".to_string(),
                args: vec![
                    Expr::Ref("s".to_string()),
                    Expr::Literal(Literal::Number(0.0)),
                    pre_char_len,
                ],
                unwrap: UnwrapMode::None,
            };
            let cmp = Expr::BinOp {
                op: BinOp::Equals,
                left: Box::new(head),
                right: Box::new(Expr::Ref("p".to_string())),
            };
            self.lifted_lambdas.push(Decl::Function {
                name: candidate.clone(),
                type_params: vec![],
                params: vec![
                    Param {
                        name: "s".to_string(),
                        ty: Type::Text,
                    },
                    Param {
                        name: "p".to_string(),
                        ty: Type::Text,
                    },
                ],
                return_type: Type::Bool,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body: vec![Spanned::unknown(Stmt::Expr(cmp))],
                span: Span::UNKNOWN,
            });
            self.sw_helper_name = Some(candidate.clone());
            candidate
        };
        Expr::Call {
            function: helper_name,
            args: vec![subject, prefix],
            unwrap: UnwrapMode::None,
        }
    }
}

pub fn parse_clear(src: &str) -> Result<Program, String> {
    let toks = lex_clear(src)?;
    // Pre-scan `record`/`enum`/`alias` and `fn`/`tool` declarations so record literals
    // parse unambiguously and free-call sugars / lifted helpers never shadow user functions.
    let mut type_names = HashSet::new();
    let mut defined_fns = HashSet::new();
    for w in toks.windows(2) {
        if let CTok::Ident(kw) = &w[0].0 {
            match &w[1].0 {
                CTok::Ident(name) => {
                    if kw == "record" || kw == "enum" || kw == "alias" {
                        type_names.insert(name.clone());
                    } else if kw == "fn" || kw == "tool" {
                        defined_fns.insert(clear_ident_to_dense(name, false, false));
                    }
                }
                CTok::RawIdent(name) => {
                    if kw == "record" || kw == "enum" || kw == "alias" {
                        type_names.insert(name.clone());
                    } else if kw == "fn" || kw == "tool" {
                        defined_fns.insert(name.clone());
                    }
                }
                _ => {}
            }
        }
    }

    let mut p = ClearParser {
        toks,
        pos: 0,
        lifted_lambdas: Vec::new(),
        lambda_counter: 0,
        scopes: Vec::new(),
        type_names,
        defined_fns,
        sw_helper_name: None,
        depth: 0,
    };
    let mut decls = Vec::new();
    let mut script_stmts: Vec<Spanned<Stmt>> = Vec::new();

    while !p.is_eof() {
        if p.at_kw("pragma")
            || p.at_kw("use")
            || p.at_kw("alias")
            || (p.at_kw("val") && matches!(p.peek2(), CTok::Ident(_)))
            || p.at_kw("record")
            || p.at_kw("enum")
            || p.at_kw("tool")
            || p.at_kw("test")
            || p.at_kw("fn")
        {
            decls.push(p.parse_decl()?);
        } else {
            if p.scopes.is_empty() {
                p.push_scope();
            }
            script_stmts.push(p.parse_stmt()?);
        }
    }
    if !p.scopes.is_empty() {
        p.pop_scope();
    }

    if !script_stmts.is_empty() {
        decls.push(Decl::Function {
            name: "main".to_string(),
            type_params: vec![],
            params: vec![],
            return_type: Type::Any,
            effect_set: None,
            effect_sigils: vec![],
            precondition: None,
            postcondition: None,
            body: script_stmts,
            span: Span::UNKNOWN,
        });
    }

    decls.extend(p.lifted_lambdas);
    Ok(Program {
        declarations: decls,
        source: Some(src.to_string()),
        ..Program::default()
    })
}

impl ClearParser {
    fn peek(&self) -> &CTok {
        self.toks
            .get(self.pos)
            .map(|(t, _)| t)
            .unwrap_or(&CTok::Eof)
    }

    fn peek2(&self) -> &CTok {
        self.toks
            .get(self.pos + 1)
            .map(|(t, _)| t)
            .unwrap_or(&CTok::Eof)
    }

    fn offset(&self) -> usize {
        self.toks.get(self.pos).map(|(_, o)| *o).unwrap_or(0)
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek(), CTok::Eof)
    }

    fn bump(&mut self) -> CTok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn at_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), CTok::Ident(s) if s == kw)
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat(&mut self, tok: &CTok) -> bool {
        if self.peek() == tok {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &CTok) -> Result<(), String> {
        if self.peek() == tok {
            self.bump();
            Ok(())
        } else {
            Err(format!(
                "expected {:?}, got {:?} at byte {}",
                tok,
                self.peek(),
                self.offset()
            ))
        }
    }

    fn parse_ident_raw(&mut self) -> Result<(String, bool), String> {
        match self.bump() {
            CTok::Ident(s) => Ok((s, false)),
            CTok::RawIdent(s) => Ok((s, true)),
            other => Err(format!(
                "expected identifier, got {:?} at byte {}",
                other,
                self.offset()
            )),
        }
    }

    fn parse_dense_ident(&mut self, is_callee: bool) -> Result<String, String> {
        let (s, raw) = self.parse_ident_raw()?;
        Ok(clear_ident_to_dense(&s, raw, is_callee))
    }

    fn parse_field_ident(&mut self) -> Result<String, String> {
        match self.bump() {
            CTok::Ident(s) | CTok::RawIdent(s) => Ok(s),
            other => Err(format!(
                "expected field name, got {:?} at byte {}",
                other,
                self.offset()
            )),
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        match self.bump() {
            CTok::Str(s) => Ok(s),
            other => Err(format!(
                "expected string, got {:?} at byte {}",
                other,
                self.offset()
            )),
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashSet::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_string());
        }
    }

    fn all_bound_vars(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for s in &self.scopes {
            out.extend(s.iter().cloned());
        }
        out
    }

    // ── Declarations ──────────────────────────────────────────────────────────

    fn parse_decl(&mut self) -> Result<Decl, String> {
        if self.eat_kw("pragma") {
            let v = match self.bump() {
                CTok::Number(n) => n,
                other => return Err(format!("expected version number, got {other:?}")),
            };
            self.eat(&CTok::Semi);
            return Ok(Decl::VersionPragma {
                version: v,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("use") {
            let reexport = self.eat_kw("reexport");
            let lazy = self.eat_kw("lazy");
            if self.eat(&CTok::Question) {
                let (pname, _) = self.parse_ident_raw()?;
                let pred = UsePredicate::from_str(&pname)
                    .ok_or_else(|| format!("unknown use predicate '{pname}'"))?;
                let path = self.parse_str()?;
                self.expect(&CTok::Colon)?;
                let alt_path = self.parse_str()?;
                self.eat(&CTok::Semi);
                return Ok(Decl::Use {
                    path,
                    only: None,
                    alias: None,
                    predicate: Some(pred),
                    alt_path: Some(alt_path),
                    reexport,
                    lazy,
                    span: Span::UNKNOWN,
                });
            }
            let path = self.parse_str()?;
            let alias = if self.eat_kw("as") {
                Some(self.parse_dense_ident(false)?)
            } else {
                None
            };
            let only = if self.eat(&CTok::LBracket) {
                let mut names = Vec::new();
                while !self.eat(&CTok::RBracket) {
                    names.push(self.parse_dense_ident(false)?);
                    self.eat(&CTok::Comma);
                }
                Some(names)
            } else {
                None
            };
            self.eat(&CTok::Semi);
            return Ok(Decl::Use {
                path,
                only,
                alias,
                predicate: None,
                alt_path: None,
                reexport,
                lazy,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("alias") {
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::Eq)?;
            let target = self.parse_type()?;
            self.eat(&CTok::Semi);
            return Ok(Decl::Alias {
                name,
                target,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("val") {
            let mut bindings = Vec::new();
            loop {
                let name = self.parse_dense_ident(false)?;
                self.expect(&CTok::Eq)?;
                let lit = self.parse_literal()?;
                bindings.push((name, lit));
                if self.eat(&CTok::Semi)
                    && matches!(self.peek(), CTok::Ident(_))
                    && matches!(self.peek2(), CTok::Eq)
                {
                    continue;
                }
                break;
            }
            self.eat(&CTok::Semi);
            return Ok(Decl::Const {
                bindings,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("record") {
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::LBrace)?;
            let mut fields = Vec::new();
            while !self.eat(&CTok::RBrace) {
                let fname = self.parse_field_ident()?;
                self.expect(&CTok::Colon)?;
                let ty = self.parse_type()?;
                fields.push(Param { name: fname, ty });
                self.eat(&CTok::Comma);
                self.eat(&CTok::Semi);
            }
            return Ok(Decl::TypeDef {
                name,
                fields,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("enum") {
            let name = self.parse_dense_ident(false)?;
            let type_params = self.parse_opt_type_params()?;
            self.expect(&CTok::LBrace)?;
            let mut variants = Vec::new();
            while !self.eat(&CTok::RBrace) {
                let vname = self.parse_dense_ident(false)?;
                let payload = if self.eat(&CTok::LParen) {
                    let ty = self.parse_type()?;
                    self.expect(&CTok::RParen)?;
                    Some(ty)
                } else {
                    None
                };
                variants.push(Variant {
                    name: vname,
                    payload,
                });
                self.eat(&CTok::Comma);
                self.eat(&CTok::Pipe);
            }
            return Ok(Decl::SumType {
                name,
                type_params,
                variants,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("tool") {
            let name = self.parse_dense_ident(false)?;
            let description = self.parse_str()?;
            let params = self.parse_param_list()?;
            self.expect(&CTok::Arrow)?;
            let return_type = self.parse_type()?;
            let mut timeout = None;
            let mut retry = None;
            let mut policy = None;
            loop {
                if self.eat_kw("timeout") {
                    if let CTok::Number(n) = self.bump() {
                        timeout = Some(n);
                    }
                } else if self.eat_kw("retry") {
                    if let CTok::Number(n) = self.bump() {
                        retry = Some(n);
                    }
                } else if self.eat_kw("policy") {
                    self.expect(&CTok::LBrace)?;
                    let mut pol = ToolPolicy {
                        domain: None,
                        tokens: None,
                        rate: None,
                    };
                    while !self.eat(&CTok::RBrace) {
                        let (k, _) = self.parse_ident_raw()?;
                        self.expect(&CTok::Colon)?;
                        match k.as_str() {
                            "domain" => pol.domain = Some(self.parse_str()?),
                            "tokens" => {
                                if let CTok::Number(n) = self.bump() {
                                    pol.tokens = Some(n);
                                }
                            }
                            "rate" => {
                                if let CTok::Number(n) = self.bump() {
                                    pol.rate = Some(n);
                                }
                            }
                            other => return Err(format!("unknown policy field '{other}'")),
                        }
                        self.eat(&CTok::Comma);
                    }
                    policy = Some(pol);
                } else {
                    break;
                }
            }
            self.eat(&CTok::Semi);
            return Ok(Decl::Tool {
                name,
                description,
                params,
                return_type,
                timeout,
                retry,
                policy,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("test") {
            let fn_name = self.parse_dense_ident(false)?;
            self.expect(&CTok::LBrace)?;
            let mut assertions = Vec::new();
            while !self.eat(&CTok::RBrace) {
                let is_err = if self.eat_kw("expect") {
                    false
                } else if self.eat_kw("expect_err") {
                    true
                } else {
                    return Err(format!(
                        "expected `expect` or `expect_err` in test block, got {:?}",
                        self.peek()
                    ));
                };
                let target = self.parse_dense_ident(true)?;
                self.expect(&CTok::LParen)?;
                let mut args = Vec::new();
                while !self.eat(&CTok::RParen) {
                    args.push(self.parse_literal()?);
                    self.eat(&CTok::Comma);
                }
                self.expect(&CTok::EqEq)?;
                let expected = self.parse_literal()?;
                self.eat(&CTok::Semi);
                if is_err {
                    assertions.push(TestAssertion::Err {
                        fn_name: target,
                        args,
                        expected_err: expected,
                        span: Span::UNKNOWN,
                    });
                } else {
                    assertions.push(TestAssertion::Ok {
                        fn_name: target,
                        args,
                        expected,
                        span: Span::UNKNOWN,
                    });
                }
            }
            return Ok(Decl::Test {
                fn_name,
                assertions,
                span: Span::UNKNOWN,
            });
        }
        if self.eat_kw("fn") {
            let name = self.parse_dense_ident(false)?;
            let type_params = self.parse_opt_type_params()?;
            let params = self.parse_param_list()?;
            let return_type = if self.eat(&CTok::Arrow) {
                self.parse_type()?
            } else {
                Type::Any
            };
            let effect_set = if self.eat(&CTok::Caret) {
                let mut effs = vec![self.parse_dense_ident(false)?];
                while self.eat(&CTok::Pipe) {
                    effs.push(self.parse_dense_ident(false)?);
                }
                Some(effs)
            } else {
                None
            };
            let mut effect_sigils = Vec::new();
            while self.eat(&CTok::Slash) {
                let (s, _) = self.parse_ident_raw()?;
                let eff =
                    Effect::from_sigil(&s).ok_or_else(|| format!("unknown effect sigil '/{s}'"))?;
                effect_sigils.push(eff);
            }
            self.push_scope();
            for p in &params {
                self.bind(&p.name);
            }
            let precondition = if self.eat_kw("requires") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            let postcondition = if self.eat_kw("ensures") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            let body = self.parse_block()?;
            self.pop_scope();
            return Ok(Decl::Function {
                name,
                type_params,
                params,
                return_type,
                effect_set,
                effect_sigils,
                precondition,
                postcondition,
                body,
                span: Span::UNKNOWN,
            });
        }
        Err(format!(
            "unexpected token {:?} at top-level byte {}",
            self.peek(),
            self.offset()
        ))
    }

    fn parse_opt_type_params(&mut self) -> Result<Vec<(String, Bound)>, String> {
        if !self.eat(&CTok::Lt) {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        while !self.eat(&CTok::Gt) {
            let name = self.parse_dense_ident(false)?;
            let bound = if self.eat(&CTok::Colon) {
                let (b, _) = self.parse_ident_raw()?;
                match b.as_str() {
                    "comparable" | "Comparable" => Bound::Comparable,
                    "numeric" | "Numeric" => Bound::Numeric,
                    "text" | "Text" => Bound::Text,
                    "any" | "Any" => Bound::Any,
                    other => return Err(format!("unknown type bound '{other}'")),
                }
            } else {
                Bound::Any
            };
            out.push((name, bound));
            self.eat(&CTok::Comma);
        }
        Ok(out)
    }

    fn parse_param_list(&mut self) -> Result<Vec<Param>, String> {
        self.expect(&CTok::LParen)?;
        let mut params = Vec::new();
        while !self.eat(&CTok::RParen) {
            let name = self.parse_dense_ident(false)?;
            let ty = if self.eat(&CTok::Colon) {
                self.parse_type()?
            } else {
                Type::Any
            };
            params.push(Param { name, ty });
            self.eat(&CTok::Comma);
        }
        Ok(params)
    }

    fn parse_type(&mut self) -> Result<Type, String> {
        self.enter_depth()?;
        let res = self.parse_type_inner();
        self.leave_depth();
        res
    }

    fn parse_type_inner(&mut self) -> Result<Type, String> {
        let (name, is_raw) = self.parse_ident_raw()?;
        if is_raw {
            return Ok(Type::Named(name));
        }
        match name.as_str() {
            "num" | "n" => Ok(Type::Number),
            "text" | "str" | "string" | "t" => Ok(Type::Text),
            "bool" | "b" => Ok(Type::Bool),
            "any" | "_" => Ok(Type::Any),
            "u32" => Ok(Type::U32),
            "u64" => Ok(Type::U64),
            "i64" => Ok(Type::I64),
            "Option" | "O" => {
                self.expect(&CTok::Lt)?;
                let inner = self.parse_type()?;
                self.expect(&CTok::Gt)?;
                Ok(Type::Optional(Box::new(inner)))
            }
            "List" | "L" => {
                self.expect(&CTok::Lt)?;
                let inner = self.parse_type()?;
                self.expect(&CTok::Gt)?;
                Ok(Type::List(Box::new(inner)))
            }
            "Map" | "M" => {
                self.expect(&CTok::Lt)?;
                let k = self.parse_type()?;
                self.expect(&CTok::Comma)?;
                let v = self.parse_type()?;
                self.expect(&CTok::Gt)?;
                Ok(Type::Map(Box::new(k), Box::new(v)))
            }
            "Result" | "R" => {
                self.expect(&CTok::Lt)?;
                let ok = self.parse_type()?;
                self.expect(&CTok::Comma)?;
                let err = self.parse_type()?;
                self.expect(&CTok::Gt)?;
                Ok(Type::Result(Box::new(ok), Box::new(err)))
            }
            "Sum" | "S" => {
                self.expect(&CTok::Lt)?;
                let mut vs = Vec::new();
                while !self.eat(&CTok::Gt) {
                    vs.push(self.parse_dense_ident(false)?);
                    self.eat(&CTok::Pipe);
                    self.eat(&CTok::Comma);
                }
                Ok(Type::Sum(vs))
            }
            "Fn" => {
                self.expect(&CTok::LParen)?;
                let mut ps = Vec::new();
                while !self.eat(&CTok::RParen) {
                    ps.push(self.parse_type()?);
                    self.eat(&CTok::Comma);
                }
                self.expect(&CTok::Arrow)?;
                let ret = self.parse_type()?;
                Ok(Type::Fn(ps, Box::new(ret)))
            }
            _ => Ok(Type::Named(clear_ident_to_dense(&name, false, false))),
        }
    }

    // ── Statements ────────────────────────────────────────────────────────────

    fn parse_block(&mut self) -> Result<Vec<Spanned<Stmt>>, String> {
        self.enter_depth()?;
        let res = (|| {
            self.expect(&CTok::LBrace)?;
            self.push_scope();
            let mut stmts = Vec::new();
            while !self.eat(&CTok::RBrace) {
                if self.is_eof() {
                    return Err("unclosed '{' block".to_string());
                }
                stmts.push(self.parse_stmt()?);
            }
            self.pop_scope();
            Ok(stmts)
        })();
        self.leave_depth();
        res
    }

    fn parse_stmt(&mut self) -> Result<Spanned<Stmt>, String> {
        self.enter_depth()?;
        let res = self.parse_stmt_inner();
        self.leave_depth();
        res
    }

    fn parse_stmt_inner(&mut self) -> Result<Spanned<Stmt>, String> {
        let start = self.offset();
        let node = if self.eat_kw("let") {
            if self.eat(&CTok::LBrace) {
                let mut bindings = Vec::new();
                while !self.eat(&CTok::RBrace) {
                    let b = self.parse_dense_ident(false)?;
                    self.bind(&b);
                    bindings.push(b);
                    self.eat(&CTok::Comma);
                }
                self.expect(&CTok::Eq)?;
                let value = self.parse_expr()?;
                self.eat(&CTok::Semi);
                Stmt::Destructure { bindings, value }
            } else {
                let name = self.parse_dense_ident(false)?;
                self.expect(&CTok::Eq)?;
                let value = self.parse_expr()?;
                self.eat(&CTok::Semi);
                self.bind(&name);
                Stmt::Let { name, value }
            }
        } else if self.eat_kw("guard") {
            let (negated, condition) = self.parse_guard_cond()?;
            let body = self.parse_block()?;
            let else_body = if self.eat_kw("else") {
                Some(self.parse_else_body()?)
            } else {
                None
            };
            Stmt::Guard {
                condition,
                negated,
                body,
                else_body,
                braceless: true,
            }
        } else if self.eat_kw("if") {
            let (negated, condition) = self.parse_guard_cond()?;
            let body = self.parse_block()?;
            let else_body = if self.eat_kw("else") {
                Some(self.parse_else_body()?)
            } else {
                None
            };
            Stmt::Guard {
                condition,
                negated,
                body,
                else_body,
                braceless: false,
            }
        } else if self.eat_kw("for") {
            let binding = self.parse_dense_ident(false)?;
            if !self.eat_kw("in") {
                return Err(format!(
                    "expected 'in' after for variable at byte {}",
                    self.offset()
                ));
            }
            let first = self.parse_expr()?;
            self.push_scope();
            self.bind(&binding);
            let stmt = if self.eat(&CTok::DotDot) {
                let end = self.parse_expr()?;
                let step = if self.eat_kw("by") {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let body = self.parse_block()?;
                Stmt::ForRange {
                    binding,
                    start: first,
                    end,
                    step,
                    body,
                }
            } else {
                let body = self.parse_block()?;
                Stmt::ForEach {
                    binding,
                    collection: first,
                    body,
                }
            };
            self.pop_scope();
            stmt
        } else if self.eat_kw("while") {
            let condition = self.parse_expr()?;
            let body = self.parse_block()?;
            Stmt::While { condition, body }
        } else if self.eat_kw("match") {
            let subject = if *self.peek() == CTok::LBrace {
                None
            } else {
                Some(self.parse_expr()?)
            };
            let arms = self.parse_match_arms()?;
            Stmt::Match { subject, arms }
        } else if self.eat_kw("return") {
            let e = self.parse_expr()?;
            self.eat(&CTok::Semi);
            Stmt::Return(e)
        } else if self.eat_kw("break") {
            let val = if matches!(self.peek(), CTok::Semi | CTok::RBrace) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.eat(&CTok::Semi);
            Stmt::Break(val)
        } else if self.eat_kw("continue") {
            self.eat(&CTok::Semi);
            Stmt::Continue
        } else if self.eat_kw("defer") {
            let expr = self.parse_expr()?;
            self.eat(&CTok::Semi);
            Stmt::Defer {
                expr,
                kind: DeferKind::Always,
            }
        } else if self.eat_kw("errdefer") {
            let expr = self.parse_expr()?;
            self.eat(&CTok::Semi);
            Stmt::Defer {
                expr,
                kind: DeferKind::OnError,
            }
        } else if matches!(self.peek(), CTok::Ident(_) | CTok::RawIdent(_))
            && *self.peek2() == CTok::Eq
        {
            // Bare reassignment `x = expr;` (without `let`) — super natural for LLMs!
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::Eq)?;
            let value = self.parse_expr()?;
            self.eat(&CTok::Semi);
            self.bind(&name);
            Stmt::Let { name, value }
        } else if matches!(self.peek(), CTok::Ident(_) | CTok::RawIdent(_))
            && *self.peek2() == CTok::PlusEq
        {
            // Convenience: `xs += v;` desugars cleanly to `xs = (xs += v)` (list append rebind!)
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::PlusEq)?;
            let rhs = self.parse_expr()?;
            self.eat(&CTok::Semi);
            Stmt::Let {
                name: name.clone(),
                value: Expr::BinOp {
                    op: BinOp::Append,
                    left: Box::new(Expr::Ref(name)),
                    right: Box::new(rhs),
                },
            }
        } else {
            let expr = self.parse_expr()?;
            self.eat(&CTok::Semi);
            Stmt::Expr(expr)
        };
        Ok(Spanned::new(
            node,
            Span {
                start,
                end: self.offset(),
            },
        ))
    }

    fn parse_guard_cond(&mut self) -> Result<(bool, Expr), String> {
        // Preserve `negated: true` on `!(cond)` emitted by `format_clear`
        if *self.peek() == CTok::Bang && *self.peek2() == CTok::LParen {
            let save = self.pos;
            self.bump(); // !
            self.bump(); // (
            let inner = self.parse_expr()?;
            if self.eat(&CTok::RParen) && *self.peek() == CTok::LBrace {
                return Ok((true, inner));
            }
            self.pos = save;
        }
        Ok((false, self.parse_expr()?))
    }

    fn parse_else_body(&mut self) -> Result<Vec<Spanned<Stmt>>, String> {
        if self.at_kw("if") {
            let nested = self.parse_stmt()?;
            Ok(vec![nested])
        } else {
            self.parse_block()
        }
    }

    fn parse_match_arms(&mut self) -> Result<Vec<MatchArm>, String> {
        self.enter_depth()?;
        let res = (|| {
            self.expect(&CTok::LBrace)?;
            let mut arms = Vec::new();
            while !self.eat(&CTok::RBrace) {
                let pattern = self.parse_pattern()?;
                self.expect(&CTok::FatArrow)?;
                self.push_scope();
                bind_pattern_vars(&pattern, &mut self.scopes);
                let body = if *self.peek() == CTok::LBrace {
                    self.parse_block()?
                } else {
                    let e = self.parse_expr()?;
                    vec![Spanned::unknown(Stmt::Expr(e))]
                };
                self.pop_scope();
                self.eat(&CTok::Comma);
                arms.push(MatchArm { pattern, body });
            }
            Ok(arms)
        })();
        self.leave_depth();
        res
    }

    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        let first = self.parse_single_pattern()?;
        if *self.peek() != CTok::Pipe {
            return Ok(first);
        }
        let mut alts = vec![first];
        while self.eat(&CTok::Pipe) {
            alts.push(self.parse_single_pattern()?);
        }
        Ok(Pattern::Or(alts))
    }

    fn parse_single_pattern(&mut self) -> Result<Pattern, String> {
        if self.at_kw("_") {
            self.bump();
            return Ok(Pattern::Wildcard);
        }
        if self.eat_kw("Ok") {
            self.expect(&CTok::LParen)?;
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::RParen)?;
            return Ok(Pattern::Ok(name));
        }
        if self.eat_kw("Err") {
            self.expect(&CTok::LParen)?;
            let name = self.parse_dense_ident(false)?;
            self.expect(&CTok::RParen)?;
            return Ok(Pattern::Err(name));
        }
        if self.eat_kw("is") {
            let ty = self.parse_type()?;
            let binding = self.parse_dense_ident(false)?;
            return Ok(Pattern::TypeIs { ty, binding });
        }
        if matches!(self.peek(), CTok::Number(_) | CTok::Str(_) | CTok::Minus)
            || self.at_kw("true")
            || self.at_kw("false")
            || self.at_kw("nil")
        {
            return Ok(Pattern::Literal(self.parse_literal()?));
        }
        let tag = self.parse_dense_ident(false)?;
        let binding = if self.eat(&CTok::LParen) {
            let b = self.parse_dense_ident(false)?;
            self.expect(&CTok::RParen)?;
            Some(b)
        } else {
            None
        };
        Ok(Pattern::Variant { tag, binding })
    }

    fn parse_literal(&mut self) -> Result<Literal, String> {
        if self.eat(&CTok::Minus) {
            if let CTok::Number(n) = self.bump() {
                return Ok(Literal::Number(-n));
            }
            return Err("expected number after '-' in literal".to_string());
        }
        match self.bump() {
            CTok::Number(n) => Ok(Literal::Number(n)),
            CTok::Str(s) => Ok(Literal::Text(s)),
            CTok::Ident(ref s) if s == "true" => Ok(Literal::Bool(true)),
            CTok::Ident(ref s) if s == "false" => Ok(Literal::Bool(false)),
            CTok::Ident(ref s) if s == "nil" => Ok(Literal::Nil),
            other => Err(format!("expected literal, got {other:?}")),
        }
    }

    // ── Expressions (Pratt / precedence climbing) ─────────────────────────────

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let res = self.parse_with_or_append();
        self.leave_depth();
        res
    }

    fn parse_with_or_append(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_coalesce()?;
        loop {
            if self.eat_kw("with") {
                self.expect(&CTok::LBrace)?;
                let mut updates = Vec::new();
                while !self.eat(&CTok::RBrace) {
                    let k = self.parse_field_ident()?;
                    self.expect(&CTok::Colon)?;
                    let v = self.parse_expr()?;
                    updates.push((k, v));
                    self.eat(&CTok::Comma);
                }
                lhs = Expr::With {
                    object: Box::new(lhs),
                    updates,
                };
            } else if self.eat(&CTok::PlusEq) {
                let rhs = self.parse_coalesce()?;
                lhs = Expr::BinOp {
                    op: BinOp::Append,
                    left: Box::new(lhs),
                    right: Box::new(rhs),
                };
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_coalesce(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_or()?;
        while self.eat(&CTok::QQ) {
            let rhs = self.parse_or()?;
            if is_known_result_expr(&lhs) {
                lhs = Expr::Call {
                    function: "default-on-err".to_string(),
                    args: vec![lhs, rhs],
                    unwrap: UnwrapMode::None,
                };
            } else {
                lhs = Expr::NilCoalesce {
                    value: Box::new(lhs),
                    default: Box::new(rhs),
                };
            }
        }
        Ok(lhs)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while self.eat(&CTok::OrOr) {
            let rhs = self.parse_and()?;
            lhs = Expr::BinOp {
                op: BinOp::Or,
                left: Box::new(lhs),
                right: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_cmp()?;
        while self.eat(&CTok::AndAnd) {
            let rhs = self.parse_cmp()?;
            lhs = Expr::BinOp {
                op: BinOp::And,
                left: Box::new(lhs),
                right: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                CTok::EqEq => BinOp::Equals,
                CTok::Neq => BinOp::NotEquals,
                CTok::Lt => BinOp::LessThan,
                CTok::Le => BinOp::LessOrEqual,
                CTok::Gt => BinOp::GreaterThan,
                CTok::Ge => BinOp::GreaterOrEqual,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_add()?;
            lhs = Expr::BinOp {
                op,
                left: Box::new(lhs),
                right: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                CTok::Plus => BinOp::Add,
                CTok::Minus => BinOp::Subtract,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = Expr::BinOp {
                op,
                left: Box::new(lhs),
                right: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                CTok::Star => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::BinOp {
                        op: BinOp::Multiply,
                        left: Box::new(lhs),
                        right: Box::new(rhs),
                    };
                }
                CTok::Slash => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::BinOp {
                        op: BinOp::Divide,
                        left: Box::new(lhs),
                        right: Box::new(rhs),
                    };
                }
                CTok::Ident(s) if s == "div" => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::BinOp {
                        op: BinOp::FloorDiv,
                        left: Box::new(lhs),
                        right: Box::new(rhs),
                    };
                }
                CTok::Percent => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Call {
                        function: "mod".to_string(),
                        args: vec![lhs, rhs],
                        unwrap: UnwrapMode::None,
                    };
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let res = self.parse_unary_inner();
        self.leave_depth();
        res
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, String> {
        if self.eat(&CTok::Bang) {
            let op = self.parse_unary()?;
            return Ok(Expr::UnaryOp {
                op: UnaryOp::Not,
                operand: Box::new(op),
            });
        }
        if self.eat(&CTok::Minus) {
            if let CTok::Number(n) = self.peek().clone() {
                self.bump();
                return Ok(Expr::Literal(Literal::Number(-n)));
            }
            let op = self.parse_unary()?;
            return Ok(Expr::UnaryOp {
                op: UnaryOp::Negate,
                operand: Box::new(op),
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&CTok::Dot) || self.eat(&CTok::DotQ) {
                let safe = matches!(self.toks[self.pos - 1].0, CTok::DotQ);
                match self.peek().clone() {
                    CTok::Number(n) if n >= 0.0 && n == (n as usize) as f64 => {
                        self.bump();
                        expr = Expr::Index {
                            object: Box::new(expr),
                            index: n as usize,
                            safe,
                        };
                    }
                    CTok::Ident(_) | CTok::RawIdent(_) => {
                        let is_raw = matches!(self.peek(), CTok::RawIdent(_));
                        let method_call_unwrap = if !safe && !is_raw {
                            match self.peek2() {
                                CTok::LParen => Some(UnwrapMode::None),
                                CTok::Bang
                                    if matches!(
                                        self.toks.get(self.pos + 2).map(|(t, _)| t),
                                        Some(CTok::LParen)
                                    ) =>
                                {
                                    Some(UnwrapMode::Propagate)
                                }
                                CTok::BangBang
                                    if matches!(
                                        self.toks.get(self.pos + 2).map(|(t, _)| t),
                                        Some(CTok::LParen)
                                    ) =>
                                {
                                    Some(UnwrapMode::Panic)
                                }
                                CTok::BangGt
                                    if matches!(
                                        self.toks.get(self.pos + 2).map(|(t, _)| t),
                                        Some(CTok::LParen)
                                    ) =>
                                {
                                    Some(UnwrapMode::PipePropagate)
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(um) = method_call_unwrap {
                            let (method, _) = self.parse_ident_raw()?;
                            if !matches!(um, UnwrapMode::None) {
                                self.bump(); // !, !!, or !>
                            }
                            self.expect(&CTok::LParen)?;
                            let mut args = Vec::new();
                            while !self.eat(&CTok::RParen) {
                                args.push(self.parse_expr()?);
                                self.eat(&CTok::Comma);
                            }
                            expr = self.desugar_method_call(expr, &method, args, um)?;
                        } else {
                            let field = self.parse_field_ident()?;
                            expr = Expr::Field {
                                object: Box::new(expr),
                                field,
                                safe,
                            };
                        }
                    }
                    other => {
                        return Err(format!("expected field or index after '.', got {other:?}"));
                    }
                }
            } else if self.eat(&CTok::LBracket) {
                let idx_expr = self.parse_expr()?;
                self.expect(&CTok::RBracket)?;
                expr = Expr::Call {
                    function: "at".to_string(),
                    args: vec![expr, idx_expr],
                    unwrap: UnwrapMode::None,
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        if self.eat(&CTok::LParen) {
            let e = self.parse_expr()?;
            self.expect(&CTok::RParen)?;
            return Ok(e);
        }
        if self.eat(&CTok::LBracket) {
            let mut items = Vec::new();
            while !self.eat(&CTok::RBracket) {
                items.push(self.parse_expr()?);
                self.eat(&CTok::Comma);
            }
            return Ok(Expr::List(items));
        }
        if self.eat(&CTok::HashBrace) {
            let mut fields = Vec::new();
            while !self.eat(&CTok::RBrace) {
                let k = self.parse_field_ident()?;
                self.expect(&CTok::Colon)?;
                let v = self.parse_expr()?;
                fields.push((k, v));
                self.eat(&CTok::Comma);
            }
            return Ok(Expr::AnonRecord { fields });
        }
        if self.eat(&CTok::Pipe) {
            // Inline lambda: `|x| expr` or `|a, b| expr` or `|x| { stmts }`
            let mut params = Vec::new();
            while !self.eat(&CTok::Pipe) {
                let pname = self.parse_dense_ident(false)?;
                let ty = if self.eat(&CTok::Colon) {
                    self.parse_type()?
                } else {
                    Type::Any
                };
                params.push(Param { name: pname, ty });
                self.eat(&CTok::Comma);
            }
            let outer_bound = self.all_bound_vars();
            self.push_scope();
            let param_names: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
            for p in &params {
                self.bind(&p.name);
            }
            let body = if *self.peek() == CTok::LBrace {
                self.parse_block()?
            } else {
                let e = self.parse_expr()?;
                vec![Spanned::unknown(Stmt::Expr(e))]
            };
            self.pop_scope();

            // Detect free variables from enclosing scopes to lift as closure captures
            let mut free_vars = Vec::new();
            let mut seen_free = HashSet::new();
            collect_free_vars_stmts(
                &body,
                &param_names,
                &outer_bound,
                &mut seen_free,
                &mut free_vars,
            );

            let idx = self.lambda_counter;
            self.lambda_counter += 1;
            let fn_name = format!("__lit_{idx}");
            let mut lifted_params = params;
            for fv in &free_vars {
                lifted_params.push(Param {
                    name: fv.clone(),
                    ty: Type::Any,
                });
            }
            self.lifted_lambdas.push(Decl::Function {
                name: fn_name.clone(),
                type_params: vec![],
                params: lifted_params,
                return_type: Type::Any,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body,
                span: Span::UNKNOWN,
            });
            if free_vars.is_empty() {
                return Ok(Expr::Ref(fn_name));
            }
            return Ok(Expr::MakeClosure {
                fn_name,
                captures: free_vars.into_iter().map(Expr::Ref).collect(),
            });
        }
        if self.eat_kw("if") {
            let cond = self.parse_expr()?;
            self.expect(&CTok::LBrace)?;
            let then_e = self.parse_expr()?;
            self.eat(&CTok::Semi);
            self.expect(&CTok::RBrace)?;
            if !self.eat_kw("else") {
                return Err("if expression requires an `else` branch".to_string());
            }
            let else_e = if self.at_kw("if") {
                self.parse_primary()?
            } else {
                self.expect(&CTok::LBrace)?;
                let e = self.parse_expr()?;
                self.eat(&CTok::Semi);
                self.expect(&CTok::RBrace)?;
                e
            };
            return Ok(Expr::Ternary {
                condition: Box::new(cond),
                then_expr: Box::new(then_e),
                else_expr: Box::new(else_e),
            });
        }
        if self.eat_kw("match") {
            let subject = if *self.peek() == CTok::LBrace {
                None
            } else {
                Some(Box::new(self.parse_expr()?))
            };
            let arms = self.parse_match_arms()?;
            return Ok(Expr::Match { subject, arms });
        }
        if self.eat_kw("Ok") {
            self.expect(&CTok::LParen)?;
            let inner = self.parse_expr()?;
            self.expect(&CTok::RParen)?;
            return Ok(Expr::Ok(Box::new(inner)));
        }
        if self.eat_kw("Err") {
            self.expect(&CTok::LParen)?;
            let inner = self.parse_expr()?;
            self.expect(&CTok::RParen)?;
            return Ok(Expr::Err(Box::new(inner)));
        }
        if self.eat_kw("todo") {
            self.expect(&CTok::LParen)?;
            let inner = self.parse_expr()?;
            self.expect(&CTok::RParen)?;
            return Ok(Expr::Todo(Box::new(inner)));
        }
        if self.eat_kw("panic") {
            self.expect(&CTok::LParen)?;
            let inner = self.parse_expr()?;
            self.expect(&CTok::RParen)?;
            return Ok(Expr::Panic(Box::new(inner)));
        }
        if self.eat_kw("closure") {
            self.expect(&CTok::LParen)?;
            let fn_name = self.parse_dense_ident(false)?;
            let mut captures = Vec::new();
            while self.eat(&CTok::Comma) {
                captures.push(self.parse_expr()?);
            }
            self.expect(&CTok::RParen)?;
            return Ok(Expr::MakeClosure { fn_name, captures });
        }
        match self.peek().clone() {
            CTok::Number(n) => {
                self.bump();
                Ok(Expr::Literal(Literal::Number(n)))
            }
            CTok::Str(s) => {
                self.bump();
                Ok(Expr::Literal(Literal::Text(s)))
            }
            CTok::Ident(ref s) if s == "true" => {
                self.bump();
                Ok(Expr::Literal(Literal::Bool(true)))
            }
            CTok::Ident(ref s) if s == "false" => {
                self.bump();
                Ok(Expr::Literal(Literal::Bool(false)))
            }
            CTok::Ident(ref s) if s == "nil" => {
                self.bump();
                Ok(Expr::Literal(Literal::Nil))
            }
            CTok::Ident(_) | CTok::RawIdent(_) => {
                let (raw_name, is_raw) = self.parse_ident_raw()?;
                // Function call: `name(args)` / `name!(args)` / `name!!(args)` / `name!>(args)`
                let unwrap = match self.peek() {
                    CTok::Bang if *self.peek2() == CTok::LParen => {
                        self.bump();
                        Some(UnwrapMode::Propagate)
                    }
                    CTok::BangBang if *self.peek2() == CTok::LParen => {
                        self.bump();
                        Some(UnwrapMode::Panic)
                    }
                    CTok::BangGt if *self.peek2() == CTok::LParen => {
                        self.bump();
                        Some(UnwrapMode::PipePropagate)
                    }
                    CTok::LParen => Some(UnwrapMode::None),
                    _ => None,
                };
                if let Some(um) = unwrap {
                    self.expect(&CTok::LParen)?;
                    let mut args = Vec::new();
                    while !self.eat(&CTok::RParen) {
                        args.push(self.parse_expr()?);
                        self.eat(&CTok::Comma);
                    }
                    let dense_candidate = clear_ident_to_dense(&raw_name, is_raw, false);
                    if !is_raw
                        && !self.defined_fns.contains(&dense_candidate)
                        && !self.scopes.iter().any(|s| s.contains(&dense_candidate))
                        && let Some(sugar) = self.desugar_free_call(&raw_name, &args, um)
                    {
                        return Ok(sugar);
                    }
                    let function = clear_ident_to_dense(&raw_name, is_raw, true);
                    return Ok(Expr::Call {
                        function,
                        args,
                        unwrap: um,
                    });
                }
                // Record construction: `TypeName { f: v, ... }` (only when followed by `{ field: ... }` or `{ }` and NOT a control-flow header!)
                if *self.peek() == CTok::LBrace && self.looks_like_record_lit(&raw_name) {
                    self.bump(); // {
                    let mut fields = Vec::new();
                    while !self.eat(&CTok::RBrace) {
                        let k = self.parse_field_ident()?;
                        self.expect(&CTok::Colon)?;
                        let v = self.parse_expr()?;
                        fields.push((k, v));
                        self.eat(&CTok::Comma);
                    }
                    let type_name = clear_ident_to_dense(&raw_name, is_raw, false);
                    return Ok(Expr::Record { type_name, fields });
                }
                let default_ref = clear_ident_to_dense(&raw_name, is_raw, false);
                let is_bound = self.scopes.iter().any(|s| s.contains(&default_ref));
                let dense_ref = if !is_raw && !is_bound {
                    clear_builtin_to_dense(&raw_name)
                        .map(str::to_string)
                        .unwrap_or(default_ref)
                } else {
                    default_ref
                };
                Ok(Expr::Ref(dense_ref))
            }
            other => Err(format!(
                "unexpected token {:?} in expression at byte {}",
                other,
                self.offset()
            )),
        }
    }

    fn looks_like_record_lit(&self, raw_name: &str) -> bool {
        // `{ field : ... }` unambiguously identifies a record literal,
        // or `{ }` if `raw_name` is a declared record type.
        let t1 = self.toks.get(self.pos + 1).map(|(t, _)| t);
        let t2 = self.toks.get(self.pos + 2).map(|(t, _)| t);
        match (t1, t2) {
            (Some(CTok::Ident(_) | CTok::RawIdent(_)), Some(CTok::Colon)) => true,
            (Some(CTok::RBrace), _) => self.type_names.contains(raw_name),
            _ => false,
        }
    }
}

fn bind_pattern_vars(pat: &Pattern, scopes: &mut [HashSet<String>]) {
    let Some(s) = scopes.last_mut() else { return };
    match pat {
        Pattern::Ok(n) | Pattern::Err(n) | Pattern::TypeIs { binding: n, .. } => {
            s.insert(n.clone());
        }
        Pattern::Variant {
            binding: Some(n), ..
        } => {
            s.insert(n.clone());
        }
        Pattern::Or(ps) => {
            for p in ps {
                bind_pattern_vars(p, scopes);
            }
        }
        _ => {}
    }
}

fn collect_free_vars_stmts(
    stmts: &[Spanned<Stmt>],
    local: &HashSet<String>,
    outer: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    let mut loc = local.clone();
    for s in stmts {
        match &s.node {
            Stmt::Let { name, value } => {
                collect_free_vars_expr(value, &loc, outer, seen, out);
                loc.insert(name.clone());
            }
            Stmt::Destructure { bindings, value } => {
                collect_free_vars_expr(value, &loc, outer, seen, out);
                for b in bindings {
                    loc.insert(b.clone());
                }
            }
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                collect_free_vars_expr(condition, &loc, outer, seen, out);
                collect_free_vars_stmts(body, &loc, outer, seen, out);
                if let Some(eb) = else_body {
                    collect_free_vars_stmts(eb, &loc, outer, seen, out);
                }
            }
            Stmt::Match { subject, arms } => {
                if let Some(su) = subject {
                    collect_free_vars_expr(su, &loc, outer, seen, out);
                }
                for arm in arms {
                    let mut arm_loc = loc.clone();
                    match &arm.pattern {
                        Pattern::Ok(n) | Pattern::Err(n) | Pattern::TypeIs { binding: n, .. } => {
                            arm_loc.insert(n.clone());
                        }
                        Pattern::Variant {
                            binding: Some(n), ..
                        } => {
                            arm_loc.insert(n.clone());
                        }
                        _ => {}
                    }
                    collect_free_vars_stmts(&arm.body, &arm_loc, outer, seen, out);
                }
            }
            Stmt::ForEach {
                binding,
                collection,
                body,
            } => {
                collect_free_vars_expr(collection, &loc, outer, seen, out);
                let mut l2 = loc.clone();
                l2.insert(binding.clone());
                collect_free_vars_stmts(body, &l2, outer, seen, out);
            }
            Stmt::ForRange {
                binding,
                start,
                end,
                step,
                body,
            } => {
                collect_free_vars_expr(start, &loc, outer, seen, out);
                collect_free_vars_expr(end, &loc, outer, seen, out);
                if let Some(st) = step {
                    collect_free_vars_expr(st, &loc, outer, seen, out);
                }
                let mut l2 = loc.clone();
                l2.insert(binding.clone());
                collect_free_vars_stmts(body, &l2, outer, seen, out);
            }
            Stmt::While { condition, body } => {
                collect_free_vars_expr(condition, &loc, outer, seen, out);
                collect_free_vars_stmts(body, &loc, outer, seen, out);
            }
            Stmt::Return(e) | Stmt::Expr(e) | Stmt::Defer { expr: e, .. } => {
                collect_free_vars_expr(e, &loc, outer, seen, out);
            }
            Stmt::Break(Some(e)) => collect_free_vars_expr(e, &loc, outer, seen, out),
            Stmt::Break(None) | Stmt::Continue => {}
        }
    }
}

fn collect_free_vars_expr(
    expr: &Expr,
    local: &HashSet<String>,
    outer: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    match expr {
        Expr::Ref(n) => {
            if !local.contains(n) && outer.contains(n) && seen.insert(n.clone()) {
                out.push(n.clone());
            }
        }
        Expr::Field { object, .. } | Expr::Index { object, .. } => {
            collect_free_vars_expr(object, local, outer, seen, out);
        }
        Expr::Call { function, args, .. } => {
            if !local.contains(function)
                && outer.contains(function)
                && seen.insert(function.clone())
            {
                out.push(function.clone());
            }
            for a in args {
                collect_free_vars_expr(a, local, outer, seen, out);
            }
        }
        Expr::List(args) => {
            for a in args {
                collect_free_vars_expr(a, local, outer, seen, out);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_free_vars_expr(left, local, outer, seen, out);
            collect_free_vars_expr(right, local, outer, seen, out);
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand) => {
            collect_free_vars_expr(operand, local, outer, seen, out);
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, v) in fields {
                collect_free_vars_expr(v, local, outer, seen, out);
            }
        }
        Expr::Match { subject, arms } => {
            if let Some(su) = subject {
                collect_free_vars_expr(su, local, outer, seen, out);
            }
            for arm in arms {
                collect_free_vars_stmts(&arm.body, local, outer, seen, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_free_vars_expr(value, local, outer, seen, out);
            collect_free_vars_expr(default, local, outer, seen, out);
        }
        Expr::With { object, updates } => {
            collect_free_vars_expr(object, local, outer, seen, out);
            for (_, v) in updates {
                collect_free_vars_expr(v, local, outer, seen, out);
            }
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_free_vars_expr(condition, local, outer, seen, out);
            collect_free_vars_expr(then_expr, local, outer, seen, out);
            collect_free_vars_expr(else_expr, local, outer, seen, out);
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures {
                collect_free_vars_expr(c, local, outer, seen, out);
            }
        }
        Expr::Literal(_) => {}
    }
}

/// Returns true if `expr` is syntactically a known `Result<T, E>`-returning
/// expression (so `expr ?? fallback` in `ilo-clear` desugars directly to
/// `default-on-err` instead of `NilCoalesce`, eliminating the `??` vs
/// `unwrap_or` mental split for agents).
fn is_known_result_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Ok(_) | Expr::Err(_) => true,
        Expr::Call {
            function,
            unwrap: UnwrapMode::None,
            ..
        } => matches!(
            function.as_str(),
            "num"
                | "rdin"
                | "rdinl"
                | "rd"
                | "rdl"
                | "wr"
                | "wrl"
                | "jpar"
                | "jpar-list"
                | "get"
                | "post"
                | "geth"
                | "posth"
                | "env"
        ),
        _ => false,
    }
}

impl ClearParser {
    fn desugar_free_call(&mut self, name: &str, args: &[Expr], unwrap: UnwrapMode) -> Option<Expr> {
        match (name, args.len()) {
            ("sort_by", 2) => Some(Expr::Call {
                function: "srt".to_string(),
                args: args.to_vec(),
                unwrap,
            }),
            ("replace", 3) => {
                let split_call = Expr::Call {
                    function: "spl".to_string(),
                    args: vec![args[0].clone(), args[1].clone()],
                    unwrap: UnwrapMode::None,
                };
                Some(Expr::Call {
                    function: "cat".to_string(),
                    args: vec![split_call, args[2].clone()],
                    unwrap,
                })
            }
            ("starts_with", 2) if matches!(unwrap, UnwrapMode::None) => {
                Some(self.desugar_starts_with(args[0].clone(), args[1].clone()))
            }
            ("floor", 1) => Some(Expr::Call {
                function: "flr".to_string(),
                args: args.to_vec(),
                unwrap,
            }),
            ("ceil", 1) => Some(Expr::Call {
                function: "cel".to_string(),
                args: args.to_vec(),
                unwrap,
            }),
            ("round", 2) => Some(Expr::Call {
                function: "rou".to_string(),
                args: args.to_vec(),
                unwrap,
            }),
            _ => None,
        }
    }

    fn desugar_method_call(
        &mut self,
        receiver: Expr,
        method: &str,
        mut args: Vec<Expr>,
        unwrap: UnwrapMode,
    ) -> Result<Expr, String> {
        let call = |function: &str, call_args: Vec<Expr>| {
            Ok(Expr::Call {
                function: function.to_string(),
                args: call_args,
                unwrap,
            })
        };
        let check_arity = |expected: usize| -> Result<(), String> {
            if args.len() != expected {
                Err(format!(
                    "method '.{method}()' expects {expected} argument(s), got {}",
                    args.len()
                ))
            } else {
                Ok(())
            }
        };
        match method {
            // Collection HOF pipelines (fn-first in canonical AST)
            "map" => {
                check_arity(1)?;
                let f = args.remove(0);
                call("map", vec![f, receiver])
            }
            "filter" => {
                check_arity(1)?;
                let f = args.remove(0);
                call("flt", vec![f, receiver])
            }
            "fold" | "reduce" => {
                // Consistent Rust-style initial-value-first order: `xs.fold(init, f)`
                // works identically for both inline lambdas and named reducer functions.
                check_arity(2)?;
                let init = args.remove(0);
                let f = args.remove(0);
                call("fld", vec![f, receiver, init])
            }
            "sort_by" => {
                check_arity(1)?;
                let f = args.remove(0);
                call("srt", vec![f, receiver])
            }
            "group_by" => {
                check_arity(1)?;
                let f = args.remove(0);
                call("grp", vec![f, receiver])
            }
            // Count-first list builtins
            "take" => {
                check_arity(1)?;
                let n = args.remove(0);
                call("take", vec![n, receiver])
            }
            "drop" => {
                check_arity(1)?;
                let n = args.remove(0);
                call("drop", vec![n, receiver])
            }
            // 0-arg list / string / math / conversion methods
            "sort" => {
                check_arity(0)?;
                call("srt", vec![receiver])
            }
            "rsort" => {
                check_arity(0)?;
                call("rsrt", vec![receiver])
            }
            "reverse" => {
                check_arity(0)?;
                call("rev", vec![receiver])
            }
            "unique" => {
                check_arity(0)?;
                call("unq", vec![receiver])
            }
            "flat" | "flatten" => {
                check_arity(0)?;
                call("flat", vec![receiver])
            }
            "sum" => {
                check_arity(0)?;
                call("sum", vec![receiver])
            }
            "avg" => {
                check_arity(0)?;
                call("avg", vec![receiver])
            }
            "len" => {
                check_arity(0)?;
                call("len", vec![receiver])
            }
            "enumerate" => {
                check_arity(0)?;
                call("enumerate", vec![receiver])
            }
            "trim" => {
                check_arity(0)?;
                call("trm", vec![receiver])
            }
            "upper" => {
                check_arity(0)?;
                call("upr", vec![receiver])
            }
            "lower" => {
                check_arity(0)?;
                call("lwr", vec![receiver])
            }
            "parse_num" => {
                check_arity(0)?;
                call("num", vec![receiver])
            }
            "chars" => {
                check_arity(0)?;
                call("chars", vec![receiver])
            }
            "to_str" => {
                check_arity(0)?;
                call("str", vec![receiver])
            }
            "abs" => {
                check_arity(0)?;
                call("abs", vec![receiver])
            }
            "floor" => {
                check_arity(0)?;
                call("flr", vec![receiver])
            }
            "ceil" => {
                check_arity(0)?;
                call("cel", vec![receiver])
            }
            // Receiver-first 1-arg and 2-arg methods
            "round" => {
                check_arity(1)?;
                let n = args.remove(0);
                call("rou", vec![receiver, n])
            }
            "split" => {
                check_arity(1)?;
                let sep = args.remove(0);
                call("spl", vec![receiver, sep])
            }
            "join" => {
                check_arity(1)?;
                let sep = args.remove(0);
                call("cat", vec![receiver, sep])
            }
            "contains" => {
                check_arity(1)?;
                let needle = args.remove(0);
                call("has", vec![receiver, needle])
            }
            "slice" => {
                check_arity(2)?;
                let start = args.remove(0);
                let end = args.remove(0);
                call("slc", vec![receiver, start, end])
            }
            "replace" => {
                check_arity(2)?;
                let old = args.remove(0);
                let new = args.remove(0);
                let split_call = Expr::Call {
                    function: "spl".to_string(),
                    args: vec![receiver, old],
                    unwrap: UnwrapMode::None,
                };
                call("cat", vec![split_call, new])
            }
            "starts_with" => {
                check_arity(1)?;
                if !matches!(unwrap, UnwrapMode::None) {
                    return Err(
                        "method '.starts_with()' does not support unwrap suffix".to_string()
                    );
                }
                let prefix = args.remove(0);
                Ok(self.desugar_starts_with(receiver, prefix))
            }
            "unwrap_or" => {
                check_arity(1)?;
                let def = args.remove(0);
                call("default-on-err", vec![receiver, def])
            }
            // Map methods
            "get" => {
                check_arity(1)?;
                let k = args.remove(0);
                call("mget", vec![receiver, k])
            }
            "get_or" => {
                check_arity(2)?;
                let k = args.remove(0);
                let def = args.remove(0);
                call("mget-or", vec![receiver, k, def])
            }
            "set" => {
                check_arity(2)?;
                let k = args.remove(0);
                let v = args.remove(0);
                call("mset", vec![receiver, k, v])
            }
            "has" => {
                check_arity(1)?;
                let k = args.remove(0);
                call("mhas", vec![receiver, k])
            }
            "del" => {
                check_arity(1)?;
                let k = args.remove(0);
                call("mdel", vec![receiver, k])
            }
            "keys" => {
                check_arity(0)?;
                call("mkeys", vec![receiver])
            }
            "vals" => {
                check_arity(0)?;
                call("mvals", vec![receiver])
            }
            "pairs" => {
                check_arity(0)?;
                call("mpairs", vec![receiver])
            }
            _ => Err(format!(
                "unknown method '.{method}()' in ilo-clear; supported methods include map, filter, fold, sort, rsort, sort_by, group_by, reverse, unique, flat, sum, avg, len, take, drop, slice, join, contains, trim, upper, lower, split, replace, starts_with, parse_num, to_str, unwrap_or, get, get_or, set, has, del, keys, vals, pairs, abs, floor, ceil, round"
            )),
        }
    }
}

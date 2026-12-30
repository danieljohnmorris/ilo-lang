//! Sound static `i64` integer-specialization analysis for the Rust backend.
//!
//! Identifies non-recursive, bounded helper functions whose numeric parameters
//! and/or numeric return values are provably exact integers well within `i64`
//! range so `emit.rs` can lower them to native `i64` arithmetic instead of
//! `f64` (avoiding float conversions, `div_euclid` floor-div overhead, and
//! integer-to-float casts in hot loops).
//!
//! Conservative by construction: any recursion, `while`/`foreach` loop,
//! unbounded CLI input, large literal (`|n| > 2^32`), deep multiplication chain
//! (depth > 2), or non-integer operation keeps `f64` semantics so `i64`
//! arithmetic can never silently wrap where `ilo`'s IEEE 754 `f64` would not.

use std::collections::{HashMap, HashSet};

use crate::ast::{BinOp, Decl, Expr, Literal, Program, Spanned, Stmt, Type, UnaryOp};

/// Maximum magnitude of integer literals allowed in `i64`-specialized code
/// (covers all `u32` hex literals up to `0xFFFF_FFFF`).
pub(crate) const MAX_INT_LIT: i64 = 1_i64 << 32;

/// Maximum magnitude of literals allowed inside a multiplication or `ForRange`
/// bound for `i64` specialization. With multiply depth <= 2, `10^6 * 10^6 =
/// 10^12 << i64::MAX (9.22e18)`, making overflow impossible.
pub(crate) const MAX_BOUNDED_OPERAND: i64 = 1_000_000;

/// Per-program specialization plan consumed by `emit.rs`.
#[derive(Debug, Default)]
pub(crate) struct IntSpecPlan {
    /// Functions whose `Type::Number` parameters can be specialized to `i64`.
    pub(crate) int_params: HashSet<String>,
    /// Functions whose `Type::Number` return value is proven integer-valued (`i64`).
    pub(crate) int_return: HashSet<String>,
    /// Per-function local variables proven to hold only `i64`-bounded integer values.
    pub(crate) int_locals: HashMap<String, HashSet<String>>,
}

/// Returns `Some(i)` if `n` is a finite exact integer within `[-MAX_INT_LIT, MAX_INT_LIT]`.
pub(crate) fn exact_int_lit(n: f64) -> Option<i64> {
    if n.is_finite() && n.fract() == 0.0 && n >= -(MAX_INT_LIT as f64) && n <= (MAX_INT_LIT as f64)
    {
        Some(n as i64)
    } else {
        None
    }
}

/// Returns `true` if `n` is a small exact integer within `[-MAX_BOUNDED_OPERAND, MAX_BOUNDED_OPERAND]`.
pub(crate) fn is_small_int_lit(n: f64) -> bool {
    exact_int_lit(n).is_some_and(|v| v.abs() <= MAX_BOUNDED_OPERAND)
}

pub(crate) fn analyze_program(program: &Program, entry: &str) -> IntSpecPlan {
    struct FnInfo<'a> {
        params: &'a [crate::ast::Param],
        ret: &'a Type,
        body: &'a [Spanned<Stmt>],
    }

    let mut fns: HashMap<String, FnInfo<'_>> = HashMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            type_params,
            params,
            return_type,
            body,
            ..
        } = decl
        {
            if !type_params.is_empty() {
                continue;
            }
            fns.insert(
                name.clone(),
                FnInfo {
                    params,
                    ret: return_type,
                    body,
                },
            );
            fn_order.push(name.clone());
        }
    }

    // Build user-function call graph to detect any recursive cycles.
    let mut callees: HashMap<String, HashSet<String>> = HashMap::new();
    for name in &fn_order {
        let mut set = HashSet::new();
        collect_callees_stmts(fns[name].body, &fns, &mut set);
        callees.insert(name.clone(), set);
    }

    let cyclic = find_cyclic_fns(&fn_order, &callees);

    // Structural eligibility: non-entry, non-cyclic, no While/ForEach loops,
    // small literal bounds on any ForRange, safe multiplication depth <= 2,
    // and no large literals (> 1e6) inside Multiply.
    let mut struct_ok: HashSet<String> = HashSet::new();
    for name in &fn_order {
        if name == entry || cyclic.contains(name) {
            continue;
        }
        let info = &fns[name];
        if !stmts_structurally_safe_for_int(info.body) {
            continue;
        }
        if max_mul_depth_stmts(info.body) > 2 {
            continue;
        }
        struct_ok.insert(name.clone());
    }

    // Also find functions that are called at least once and collect all call-site
    // arguments per (caller, callee).
    let mut callers_of: HashMap<String, Vec<(String, Vec<&Expr>)>> = HashMap::new();
    for name in &fn_order {
        collect_call_sites_stmts(name, fns[name].body, &fns, &mut callers_of);
    }

    // Start optimistically with all structurally safe functions in `int_params`
    // and `int_return` (when return type is Number), then monotonically prune
    // until a sound fixpoint is reached.
    let mut int_params: HashSet<String> = struct_ok
        .iter()
        .filter(|n| {
            fns[*n].params.iter().any(|p| p.ty == Type::Number)
                && callers_of.get(*n).is_some_and(|cs| !cs.is_empty())
        })
        .cloned()
        .collect();

    let mut int_return: HashSet<String> = struct_ok
        .iter()
        .filter(|n| fns[*n].ret == &Type::Number)
        .cloned()
        .collect();

    loop {
        let mut changed = false;

        // 1. Prune `int_params`: every call site to `callee` must pass
        //    integer-bounded arguments for every `Type::Number` parameter.
        let cur_params: Vec<String> = int_params.iter().cloned().collect();
        for callee in cur_params {
            let c_info = &fns[&callee];
            let ok = callers_of.get(&callee).is_some_and(|sites| {
                !sites.is_empty()
                    && sites.iter().all(|(caller, args)| {
                        if args.len() != c_info.params.len() {
                            return false;
                        }
                        let env = infer_int_locals(
                            fns[caller].params,
                            fns[caller].body,
                            int_params.contains(caller),
                            &int_return,
                        );
                        args.iter().zip(c_info.params.iter()).all(|(arg, p)| {
                            if p.ty != Type::Number {
                                return true;
                            }
                            expr_is_int_bounded(arg, &env, &int_return)
                        })
                    })
            });
            if !ok {
                int_params.remove(&callee);
                changed = true;
            }
        }

        // 2. Prune `int_return`: every returned expression in `f` must be
        //    provably integer-valued (and bounded within `i64`).
        let cur_rets: Vec<String> = int_return.iter().cloned().collect();
        for name in cur_rets {
            let info = &fns[&name];
            let env = infer_int_locals(
                info.params,
                info.body,
                int_params.contains(&name),
                &int_return,
            );
            if !stmts_return_int(info.body, &env, &int_return, true) {
                int_return.remove(&name);
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    // Never specialize a function's params if `atan2` could receive a `mod`
    // expression (since `i64 %` does not preserve `-0.0` sign bit).
    int_params.retain(|name| !stmts_has_atan2_of_mod(fns[name].body));

    // Compute per-function integer-local sets for all structurally safe functions
    // (plus `entry`, so literal-bound loop helpers like `s = ?<z 26 ...` stay `i64`
    // when feeding `i64`-specialized callees).
    let mut int_locals: HashMap<String, HashSet<String>> = HashMap::new();
    for name in &fn_order {
        if struct_ok.contains(name) || name == entry {
            let info = &fns[name];
            let env = infer_int_locals(
                info.params,
                info.body,
                int_params.contains(name),
                &int_return,
            );
            int_locals.insert(name.clone(), env);
        }
    }

    IntSpecPlan {
        int_params,
        int_return,
        int_locals,
    }
}

/// Infer which local variables in a function are provably integer-valued on
/// every assignment (conservative flow-insensitive over the function body).
fn infer_int_locals(
    params: &[crate::ast::Param],
    body: &[Spanned<Stmt>],
    params_are_int: bool,
    int_return: &HashSet<String>,
) -> HashSet<String> {
    let mut int_vars: HashSet<String> = HashSet::new();
    let mut non_int_vars: HashSet<String> = HashSet::new();

    for p in params {
        if params_are_int && p.ty == Type::Number {
            int_vars.insert(p.name.clone());
        } else {
            non_int_vars.insert(p.name.clone());
        }
    }

    // Collect ForRange loop bindings with small literal bounds first.
    collect_for_range_int_vars(body, &mut int_vars, &mut non_int_vars);

    // Fixpoint over `Stmt::Let` bindings.
    loop {
        let mut changed = false;
        scan_let_int_vars(
            body,
            int_return,
            &mut int_vars,
            &mut non_int_vars,
            &mut changed,
        );
        if !changed {
            break;
        }
    }

    int_vars
        .into_iter()
        .filter(|v| !non_int_vars.contains(v))
        .collect()
}

fn collect_for_range_int_vars(
    stmts: &[Spanned<Stmt>],
    int_vars: &mut HashSet<String>,
    non_int_vars: &mut HashSet<String>,
) {
    for s in stmts {
        match &s.node {
            Stmt::ForRange {
                binding,
                start,
                end,
                step: None,
                body,
            } => {
                if matches!(start, Expr::Literal(Literal::Number(a)) if is_small_int_lit(*a))
                    && matches!(end, Expr::Literal(Literal::Number(b)) if is_small_int_lit(*b))
                {
                    int_vars.insert(binding.clone());
                } else {
                    non_int_vars.insert(binding.clone());
                }
                collect_for_range_int_vars(body, int_vars, non_int_vars);
            }
            Stmt::ForRange { binding, body, .. } | Stmt::ForEach { binding, body, .. } => {
                non_int_vars.insert(binding.clone());
                collect_for_range_int_vars(body, int_vars, non_int_vars);
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                collect_for_range_int_vars(body, int_vars, non_int_vars);
                if let Some(eb) = else_body {
                    collect_for_range_int_vars(eb, int_vars, non_int_vars);
                }
            }
            Stmt::While { body, .. } => {
                collect_for_range_int_vars(body, int_vars, non_int_vars);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    collect_for_range_int_vars(&a.body, int_vars, non_int_vars);
                }
            }
            Stmt::Destructure { bindings, .. } => {
                for b in bindings {
                    non_int_vars.insert(b.clone());
                }
            }
            _ => {}
        }
    }
}

fn scan_let_int_vars(
    stmts: &[Spanned<Stmt>],
    int_return: &HashSet<String>,
    int_vars: &mut HashSet<String>,
    non_int_vars: &mut HashSet<String>,
    changed: &mut bool,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { name, value } => {
                if non_int_vars.contains(name) {
                    continue;
                }
                let currently_int: HashSet<String> = int_vars
                    .iter()
                    .filter(|v| !non_int_vars.contains(*v))
                    .cloned()
                    .collect();
                if expr_is_int_bounded(value, &currently_int, int_return) {
                    if int_vars.insert(name.clone()) {
                        *changed = true;
                    }
                } else if non_int_vars.insert(name.clone()) {
                    *changed = true;
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                scan_let_int_vars(body, int_return, int_vars, non_int_vars, changed);
                if let Some(eb) = else_body {
                    scan_let_int_vars(eb, int_return, int_vars, non_int_vars, changed);
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } | Stmt::While { body, .. } => {
                scan_let_int_vars(body, int_return, int_vars, non_int_vars, changed);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    scan_let_int_vars(&a.body, int_return, int_vars, non_int_vars, changed);
                }
            }
            _ => {}
        }
    }
}

/// Returns `true` if `expr` is provably an integer value safe for `i64`.
fn expr_is_int_bounded(
    expr: &Expr,
    int_vars: &HashSet<String>,
    int_return: &HashSet<String>,
) -> bool {
    match expr {
        Expr::Literal(Literal::Number(n)) => exact_int_lit(*n).is_some(),
        Expr::Ref(name) => int_vars.contains(name),
        Expr::UnaryOp {
            op: UnaryOp::Negate,
            operand,
        } => expr_is_int_bounded(operand, int_vars, int_return),
        Expr::BinOp { op, left, right } => match op {
            BinOp::Add | BinOp::Subtract | BinOp::FloorDiv => {
                expr_is_int_bounded(left, int_vars, int_return)
                    && expr_is_int_bounded(right, int_vars, int_return)
            }
            BinOp::Multiply => {
                let l_ok = expr_is_int_bounded(left, int_vars, int_return)
                    && !matches!(left.as_ref(), Expr::Literal(Literal::Number(n)) if !is_small_int_lit(*n));
                let r_ok = expr_is_int_bounded(right, int_vars, int_return)
                    && !matches!(right.as_ref(), Expr::Literal(Literal::Number(n)) if !is_small_int_lit(*n));
                l_ok && r_ok
            }
            _ => false,
        },
        Expr::Ternary {
            then_expr,
            else_expr,
            ..
        } => {
            expr_is_int_bounded(then_expr, int_vars, int_return)
                && expr_is_int_bounded(else_expr, int_vars, int_return)
        }
        Expr::Call {
            function,
            args,
            unwrap,
        } => {
            if *unwrap != crate::ast::UnwrapMode::None {
                return false;
            }
            if int_return.contains(function) {
                return true;
            }
            match (function.as_str(), args.len()) {
                ("abs" | "neg" | "flr" | "cel" | "rou", 1) => {
                    expr_is_int_bounded(&args[0], int_vars, int_return)
                }
                ("min" | "max" | "mod", 2) => {
                    expr_is_int_bounded(&args[0], int_vars, int_return)
                        && expr_is_int_bounded(&args[1], int_vars, int_return)
                }
                ("clamp", 3) => {
                    expr_is_int_bounded(&args[0], int_vars, int_return)
                        && expr_is_int_bounded(&args[1], int_vars, int_return)
                        && expr_is_int_bounded(&args[2], int_vars, int_return)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn stmts_return_int(
    stmts: &[Spanned<Stmt>],
    int_vars: &HashSet<String>,
    int_return: &HashSet<String>,
    is_tail: bool,
) -> bool {
    if stmts.is_empty() {
        return true;
    }
    let last_idx = stmts.len() - 1;
    for (idx, s) in stmts.iter().enumerate() {
        let stmt_tail = is_tail && idx == last_idx;
        match &s.node {
            Stmt::Return(e) => {
                if !expr_is_int_bounded(e, int_vars, int_return) {
                    return false;
                }
            }
            Stmt::Expr(e) if stmt_tail => {
                if !expr_is_int_bounded(e, int_vars, int_return) {
                    return false;
                }
            }
            Stmt::Let { value, .. } if stmt_tail => {
                if !expr_is_int_bounded(value, int_vars, int_return) {
                    return false;
                }
            }
            Stmt::Guard {
                body,
                else_body,
                braceless,
                ..
            } => {
                let inner_tail = *braceless || stmt_tail;
                if !stmts_return_int(body, int_vars, int_return, inner_tail) {
                    return false;
                }
                if let Some(eb) = else_body
                    && !stmts_return_int(eb, int_vars, int_return, stmt_tail)
                {
                    return false;
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } | Stmt::While { body, .. } => {
                if !stmts_return_int(body, int_vars, int_return, stmt_tail) {
                    return false;
                }
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    if !stmts_return_int(&a.body, int_vars, int_return, stmt_tail) {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}

fn stmts_structurally_safe_for_int(stmts: &[Spanned<Stmt>]) -> bool {
    for s in stmts {
        match &s.node {
            Stmt::While { .. } | Stmt::ForEach { .. } => return false,
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                if step.is_some() {
                    return false;
                }
                let bounds_ok = matches!(start, Expr::Literal(Literal::Number(a)) if is_small_int_lit(*a))
                    && matches!(end, Expr::Literal(Literal::Number(b)) if is_small_int_lit(*b));
                if !bounds_ok || !stmts_structurally_safe_for_int(body) {
                    return false;
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                if !stmts_structurally_safe_for_int(body) {
                    return false;
                }
                if let Some(eb) = else_body
                    && !stmts_structurally_safe_for_int(eb)
                {
                    return false;
                }
            }
            Stmt::Match { arms, .. }
                if !arms
                    .iter()
                    .all(|a| stmts_structurally_safe_for_int(&a.body)) =>
            {
                return false;
            }
            _ => {}
        }
    }
    true
}

fn max_mul_depth_stmts(stmts: &[Spanned<Stmt>]) -> usize {
    let mut m = 0;
    for s in stmts {
        let d = match &s.node {
            Stmt::Let { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value)
            | Stmt::Destructure { value, .. } => max_mul_depth_expr(value),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => max_mul_depth_expr(condition)
                .max(max_mul_depth_stmts(body))
                .max(else_body.as_ref().map_or(0, |b| max_mul_depth_stmts(b))),
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => max_mul_depth_expr(start)
                .max(max_mul_depth_expr(end))
                .max(step.as_ref().map_or(0, max_mul_depth_expr))
                .max(max_mul_depth_stmts(body)),
            Stmt::ForEach {
                collection, body, ..
            } => max_mul_depth_expr(collection).max(max_mul_depth_stmts(body)),
            Stmt::While { condition, body } => {
                max_mul_depth_expr(condition).max(max_mul_depth_stmts(body))
            }
            Stmt::Match { subject, arms } => subject.as_ref().map_or(0, max_mul_depth_expr).max(
                arms.iter()
                    .map(|a| max_mul_depth_stmts(&a.body))
                    .max()
                    .unwrap_or(0),
            ),
            Stmt::Break(opt) => opt.as_ref().map_or(0, max_mul_depth_expr),
            Stmt::Defer { expr, .. } => max_mul_depth_expr(expr),
            Stmt::Continue => 0,
        };
        m = m.max(d);
    }
    m
}

fn max_mul_depth_expr(expr: &Expr) -> usize {
    match expr {
        Expr::BinOp {
            op: BinOp::Multiply,
            left,
            right,
        } => 1 + max_mul_depth_expr(left).max(max_mul_depth_expr(right)),
        Expr::BinOp { left, right, .. } => max_mul_depth_expr(left).max(max_mul_depth_expr(right)),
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
        | Expr::Panic(operand) => max_mul_depth_expr(operand),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => max_mul_depth_expr(condition)
            .max(max_mul_depth_expr(then_expr))
            .max(max_mul_depth_expr(else_expr)),
        Expr::Call { args, .. } | Expr::List(args) => {
            args.iter().map(max_mul_depth_expr).max().unwrap_or(0)
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => fields
            .iter()
            .map(|(_, e)| max_mul_depth_expr(e))
            .max()
            .unwrap_or(0),
        Expr::With { object, updates } => max_mul_depth_expr(object).max(
            updates
                .iter()
                .map(|(_, e)| max_mul_depth_expr(e))
                .max()
                .unwrap_or(0),
        ),
        Expr::NilCoalesce { value, default } => {
            max_mul_depth_expr(value).max(max_mul_depth_expr(default))
        }
        Expr::Match { subject, arms } => subject.as_deref().map_or(0, max_mul_depth_expr).max(
            arms.iter()
                .map(|a| max_mul_depth_stmts(&a.body))
                .max()
                .unwrap_or(0),
        ),
        Expr::MakeClosure { captures, .. } => {
            captures.iter().map(max_mul_depth_expr).max().unwrap_or(0)
        }
        Expr::Literal(_) | Expr::Ref(_) => 0,
    }
}

fn stmts_has_atan2_of_mod(stmts: &[Spanned<Stmt>]) -> bool {
    // Check whether any `atan2` call receives a `mod` expression directly or
    // via a local variable assigned from `mod` (preserving `-0.0` sign bit).
    let mut mod_vars: HashSet<String> = HashSet::new();
    let mut found = false;

    fn expr_uses_mod(expr: &Expr, mod_vars: &HashSet<String>) -> bool {
        match expr {
            Expr::Call { function, args, .. } => {
                function == "mod" || args.iter().any(|a| expr_uses_mod(a, mod_vars))
            }
            Expr::Ref(n) => mod_vars.contains(n),
            Expr::BinOp { left, right, .. } => {
                expr_uses_mod(left, mod_vars) || expr_uses_mod(right, mod_vars)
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
            | Expr::Panic(operand) => expr_uses_mod(operand, mod_vars),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                expr_uses_mod(condition, mod_vars)
                    || expr_uses_mod(then_expr, mod_vars)
                    || expr_uses_mod(else_expr, mod_vars)
            }
            Expr::List(items)
            | Expr::MakeClosure {
                captures: items, ..
            } => items.iter().any(|i| expr_uses_mod(i, mod_vars)),
            Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
                fields.iter().any(|(_, e)| expr_uses_mod(e, mod_vars))
            }
            Expr::With { object, updates } => {
                expr_uses_mod(object, mod_vars)
                    || updates.iter().any(|(_, e)| expr_uses_mod(e, mod_vars))
            }
            Expr::NilCoalesce { value, default } => {
                expr_uses_mod(value, mod_vars) || expr_uses_mod(default, mod_vars)
            }
            Expr::Match { subject, arms } => {
                subject.as_ref().is_some_and(|s| expr_uses_mod(s, mod_vars))
                    || arms.iter().any(|a| {
                        a.body.iter().any(|st| match &st.node {
                            Stmt::Expr(e) | Stmt::Return(e) | Stmt::Let { value: e, .. } => {
                                expr_uses_mod(e, mod_vars)
                            }
                            _ => false,
                        })
                    })
            }
            Expr::Literal(_) => false,
        }
    }

    fn walk_expr(expr: &Expr, mod_vars: &HashSet<String>, found: &mut bool) {
        if *found {
            return;
        }
        match expr {
            Expr::Call { function, args, .. } => {
                if function == "atan2" && args.iter().any(|a| expr_uses_mod(a, mod_vars)) {
                    *found = true;
                    return;
                }
                for a in args {
                    walk_expr(a, mod_vars, found);
                }
            }
            Expr::BinOp { left, right, .. } => {
                walk_expr(left, mod_vars, found);
                walk_expr(right, mod_vars, found);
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
            | Expr::Panic(operand) => walk_expr(operand, mod_vars, found),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                walk_expr(condition, mod_vars, found);
                walk_expr(then_expr, mod_vars, found);
                walk_expr(else_expr, mod_vars, found);
            }
            Expr::List(items)
            | Expr::MakeClosure {
                captures: items, ..
            } => {
                for i in items {
                    walk_expr(i, mod_vars, found);
                }
            }
            Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
                for (_, e) in fields {
                    walk_expr(e, mod_vars, found);
                }
            }
            Expr::With { object, updates } => {
                walk_expr(object, mod_vars, found);
                for (_, e) in updates {
                    walk_expr(e, mod_vars, found);
                }
            }
            Expr::NilCoalesce { value, default } => {
                walk_expr(value, mod_vars, found);
                walk_expr(default, mod_vars, found);
            }
            Expr::Match { subject, arms } => {
                if let Some(sub) = subject {
                    walk_expr(sub, mod_vars, found);
                }
                for a in arms {
                    let mut nested = mod_vars.clone();
                    walk_stmts(&a.body, &mut nested, found);
                }
            }
            Expr::Literal(_) | Expr::Ref(_) => {}
        }
    }

    fn walk_stmts(stmts: &[Spanned<Stmt>], mod_vars: &mut HashSet<String>, found: &mut bool) {
        for s in stmts {
            if *found {
                return;
            }
            match &s.node {
                Stmt::Let { name, value } => {
                    walk_expr(value, mod_vars, found);
                    if expr_uses_mod(value, mod_vars) {
                        mod_vars.insert(name.clone());
                    }
                }
                Stmt::Return(value) | Stmt::Expr(value) | Stmt::Destructure { value, .. } => {
                    walk_expr(value, mod_vars, found)
                }
                Stmt::Guard {
                    condition,
                    body,
                    else_body,
                    ..
                } => {
                    walk_expr(condition, mod_vars, found);
                    walk_stmts(body, mod_vars, found);
                    if let Some(eb) = else_body {
                        walk_stmts(eb, mod_vars, found);
                    }
                }
                Stmt::ForRange {
                    start,
                    end,
                    step,
                    body,
                    ..
                } => {
                    walk_expr(start, mod_vars, found);
                    walk_expr(end, mod_vars, found);
                    if let Some(st) = step {
                        walk_expr(st, mod_vars, found);
                    }
                    walk_stmts(body, mod_vars, found);
                }
                Stmt::ForEach {
                    collection, body, ..
                } => {
                    walk_expr(collection, mod_vars, found);
                    walk_stmts(body, mod_vars, found);
                }
                Stmt::While { condition, body } => {
                    walk_expr(condition, mod_vars, found);
                    walk_stmts(body, mod_vars, found);
                }
                Stmt::Match { subject, arms } => {
                    if let Some(sub) = subject {
                        walk_expr(sub, mod_vars, found);
                    }
                    for a in arms {
                        walk_stmts(&a.body, mod_vars, found);
                    }
                }
                Stmt::Break(opt) => {
                    if let Some(e) = opt {
                        walk_expr(e, mod_vars, found);
                    }
                }
                Stmt::Defer { expr, .. } => walk_expr(expr, mod_vars, found),
                Stmt::Continue => {}
            }
        }
    }

    walk_stmts(stmts, &mut mod_vars, &mut found);
    found
}

fn collect_callees_stmts<T>(
    stmts: &[Spanned<Stmt>],
    fns: &HashMap<String, T>,
    out: &mut HashSet<String>,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value)
            | Stmt::Destructure { value, .. } => collect_callees_expr(value, fns, out),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                collect_callees_expr(condition, fns, out);
                collect_callees_stmts(body, fns, out);
                if let Some(eb) = else_body {
                    collect_callees_stmts(eb, fns, out);
                }
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_callees_expr(start, fns, out);
                collect_callees_expr(end, fns, out);
                if let Some(st) = step {
                    collect_callees_expr(st, fns, out);
                }
                collect_callees_stmts(body, fns, out);
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                collect_callees_expr(collection, fns, out);
                collect_callees_stmts(body, fns, out);
            }
            Stmt::While { condition, body } => {
                collect_callees_expr(condition, fns, out);
                collect_callees_stmts(body, fns, out);
            }
            Stmt::Match { subject, arms } => {
                if let Some(sub) = subject {
                    collect_callees_expr(sub, fns, out);
                }
                for a in arms {
                    collect_callees_stmts(&a.body, fns, out);
                }
            }
            Stmt::Break(opt) => {
                if let Some(e) = opt {
                    collect_callees_expr(e, fns, out);
                }
            }
            Stmt::Defer { expr, .. } => collect_callees_expr(expr, fns, out),
            Stmt::Continue => {}
        }
    }
}

fn collect_callees_expr<T>(expr: &Expr, fns: &HashMap<String, T>, out: &mut HashSet<String>) {
    match expr {
        Expr::Call { function, args, .. } => {
            if fns.contains_key(function) {
                out.insert(function.clone());
            }
            for a in args {
                collect_callees_expr(a, fns, out);
            }
        }
        Expr::MakeClosure { fn_name, captures } => {
            if fns.contains_key(fn_name) {
                out.insert(fn_name.clone());
            }
            for c in captures {
                collect_callees_expr(c, fns, out);
            }
        }
        Expr::Ref(name) => {
            if fns.contains_key(name) {
                out.insert(name.clone());
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_callees_expr(left, fns, out);
            collect_callees_expr(right, fns, out);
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
        | Expr::Panic(operand) => collect_callees_expr(operand, fns, out),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_callees_expr(condition, fns, out);
            collect_callees_expr(then_expr, fns, out);
            collect_callees_expr(else_expr, fns, out);
        }
        Expr::List(items) => {
            for i in items {
                collect_callees_expr(i, fns, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, e) in fields {
                collect_callees_expr(e, fns, out);
            }
        }
        Expr::With { object, updates } => {
            collect_callees_expr(object, fns, out);
            for (_, e) in updates {
                collect_callees_expr(e, fns, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_callees_expr(value, fns, out);
            collect_callees_expr(default, fns, out);
        }
        Expr::Match { subject, arms } => {
            if let Some(sub) = subject {
                collect_callees_expr(sub, fns, out);
            }
            for a in arms {
                collect_callees_stmts(&a.body, fns, out);
            }
        }
        Expr::Literal(_) => {}
    }
}

fn find_cyclic_fns(
    fn_order: &[String],
    callees: &HashMap<String, HashSet<String>>,
) -> HashSet<String> {
    let mut cyclic = HashSet::new();
    for start in fn_order {
        // BFS from `start`'s direct callees: if `start` is reachable, `start` is in a cycle.
        let mut visited: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&str> = callees
            .get(start)
            .into_iter()
            .flat_map(|s| s.iter().map(String::as_str))
            .collect();
        while let Some(cur) = stack.pop() {
            if cur == start.as_str() {
                cyclic.insert(start.clone());
                break;
            }
            if visited.insert(cur)
                && let Some(nexts) = callees.get(cur)
            {
                for n in nexts {
                    stack.push(n.as_str());
                }
            }
        }
    }
    cyclic
}

fn collect_call_sites_stmts<'a, T>(
    caller: &str,
    stmts: &'a [Spanned<Stmt>],
    fns: &HashMap<String, T>,
    out: &mut HashMap<String, Vec<(String, Vec<&'a Expr>)>>,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value)
            | Stmt::Destructure { value, .. } => collect_call_sites_expr(caller, value, fns, out),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                collect_call_sites_expr(caller, condition, fns, out);
                collect_call_sites_stmts(caller, body, fns, out);
                if let Some(eb) = else_body {
                    collect_call_sites_stmts(caller, eb, fns, out);
                }
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_call_sites_expr(caller, start, fns, out);
                collect_call_sites_expr(caller, end, fns, out);
                if let Some(st) = step {
                    collect_call_sites_expr(caller, st, fns, out);
                }
                collect_call_sites_stmts(caller, body, fns, out);
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                collect_call_sites_expr(caller, collection, fns, out);
                collect_call_sites_stmts(caller, body, fns, out);
            }
            Stmt::While { condition, body } => {
                collect_call_sites_expr(caller, condition, fns, out);
                collect_call_sites_stmts(caller, body, fns, out);
            }
            Stmt::Match { subject, arms } => {
                if let Some(sub) = subject {
                    collect_call_sites_expr(caller, sub, fns, out);
                }
                for a in arms {
                    collect_call_sites_stmts(caller, &a.body, fns, out);
                }
            }
            Stmt::Break(opt) => {
                if let Some(e) = opt {
                    collect_call_sites_expr(caller, e, fns, out);
                }
            }
            Stmt::Defer { expr, .. } => collect_call_sites_expr(caller, expr, fns, out),
            Stmt::Continue => {}
        }
    }
}

fn collect_call_sites_expr<'a, T>(
    caller: &str,
    expr: &'a Expr,
    fns: &HashMap<String, T>,
    out: &mut HashMap<String, Vec<(String, Vec<&'a Expr>)>>,
) {
    match expr {
        Expr::Call { function, args, .. } => {
            if fns.contains_key(function) {
                out.entry(function.clone())
                    .or_default()
                    .push((caller.to_string(), args.iter().collect()));
            }
            for a in args {
                collect_call_sites_expr(caller, a, fns, out);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_call_sites_expr(caller, left, fns, out);
            collect_call_sites_expr(caller, right, fns, out);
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
        | Expr::Panic(operand) => collect_call_sites_expr(caller, operand, fns, out),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_call_sites_expr(caller, condition, fns, out);
            collect_call_sites_expr(caller, then_expr, fns, out);
            collect_call_sites_expr(caller, else_expr, fns, out);
        }
        Expr::List(items)
        | Expr::MakeClosure {
            captures: items, ..
        } => {
            for i in items {
                collect_call_sites_expr(caller, i, fns, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, e) in fields {
                collect_call_sites_expr(caller, e, fns, out);
            }
        }
        Expr::With { object, updates } => {
            collect_call_sites_expr(caller, object, fns, out);
            for (_, e) in updates {
                collect_call_sites_expr(caller, e, fns, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_call_sites_expr(caller, value, fns, out);
            collect_call_sites_expr(caller, default, fns, out);
        }
        Expr::Match { subject, arms } => {
            if let Some(sub) = subject {
                collect_call_sites_expr(caller, sub, fns, out);
            }
            for a in arms {
                collect_call_sites_stmts(caller, &a.body, fns, out);
            }
        }
        Expr::Literal(_) | Expr::Ref(_) => {}
    }
}

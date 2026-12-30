//! Sound interval-bounded static `i64` specialization analysis for the Rust backend.
//!
//! Tracks exact `i128` value intervals `[min, max]` across literals, `ForRange`
//! bounds, local variables, arithmetic expressions, and user-function calls.
//! A numeric parameter, local, or return value is specialized to `i64` ONLY
//! when its interval is proven to stay within `[-SAFE_INT_LIMIT, SAFE_INT_LIMIT]`
//! (`±2^52`, where IEEE 754 `f64` represents every integer with 0 ULP error AND
//! `i64` arithmetic can never overflow or wrap).
//!
//! Additional soundness invariants:
//! - Recursive functions, `entry`, functions containing `while`/`foreach`, and
//!   functions referenced as HOF callbacks (`Expr::Ref` / `MakeClosure`) stay on `f64`.
//! - If the program contains `atan2`, any expression involving `mod` is excluded
//!   from `i64` specialization so `-0.0` sign bits are never lost across calls.

use std::collections::{HashMap, HashSet};

use crate::ast::{BinOp, Decl, Expr, Literal, Program, Spanned, Stmt, Type, UnaryOp, UnwrapMode};

/// Exact-`f64` and overflow-free `i64` integer bound: `2^52 = 4,503,599,627,370,496`.
/// Every integer in `[-SAFE_INT_LIMIT, SAFE_INT_LIMIT]` is represented identically
/// in IEEE 754 `f64` and `i64` (and covers all `u32` hex colors `<= 2^32`).
pub(crate) const SAFE_INT_LIMIT: i128 = 1_i128 << 52;

/// Small bound for literal `ForRange` loop indices (`|n| <= 1_000_000`).
pub(crate) const MAX_BOUNDED_OPERAND: i64 = 1_000_000;

/// Three-state abstract lattice for monotone interval propagation:
/// `Pending` (bottom) -> `Bounded(Bounds)` -> `Invalid` (top).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundState {
    Pending,
    Bounded(Bounds),
    Invalid,
}

impl BoundState {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Pending, x) | (x, Self::Pending) => x,
            (Self::Bounded(a), Self::Bounded(b)) => match a.join(b) {
                Some(j) => Self::Bounded(j),
                None => Self::Invalid,
            },
        }
    }

    fn map1(self, f: impl FnOnce(Bounds) -> Option<Bounds>) -> Self {
        match self {
            Self::Pending => Self::Pending,
            Self::Invalid => Self::Invalid,
            Self::Bounded(b) => match f(b) {
                Some(r) => Self::Bounded(r),
                None => Self::Invalid,
            },
        }
    }

    fn map2(self, rhs: Self, f: impl FnOnce(Bounds, Bounds) -> Option<Bounds>) -> Self {
        match (self, rhs) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Pending, _) | (_, Self::Pending) => Self::Pending,
            (Self::Bounded(a), Self::Bounded(b)) => match f(a, b) {
                Some(r) => Self::Bounded(r),
                None => Self::Invalid,
            },
        }
    }
}

/// Closed integer interval `[min, max]` using `i128` so overflow checks are exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    min: i128,
    max: i128,
}

impl Bounds {
    fn point(v: i128) -> Option<Self> {
        Self::checked(v, v)
    }

    fn checked(min: i128, max: i128) -> Option<Self> {
        if min <= max && min >= -SAFE_INT_LIMIT && max <= SAFE_INT_LIMIT {
            Some(Self { min, max })
        } else {
            None
        }
    }

    fn join(self, other: Self) -> Option<Self> {
        Self::checked(self.min.min(other.min), self.max.max(other.max))
    }

    fn add(self, rhs: Self) -> Option<Self> {
        Self::checked(
            self.min.checked_add(rhs.min)?,
            self.max.checked_add(rhs.max)?,
        )
    }

    fn sub(self, rhs: Self) -> Option<Self> {
        Self::checked(
            self.min.checked_sub(rhs.max)?,
            self.max.checked_sub(rhs.min)?,
        )
    }

    fn neg(self) -> Option<Self> {
        Self::checked(self.max.checked_neg()?, self.min.checked_neg()?)
    }

    fn mul(self, rhs: Self) -> Option<Self> {
        let p1 = self.min.checked_mul(rhs.min)?;
        let p2 = self.min.checked_mul(rhs.max)?;
        let p3 = self.max.checked_mul(rhs.min)?;
        let p4 = self.max.checked_mul(rhs.max)?;
        let lo = p1.min(p2).min(p3).min(p4);
        let hi = p1.max(p2).max(p3).max(p4);
        Self::checked(lo, hi)
    }

    fn abs(self) -> Option<Self> {
        if self.min >= 0 {
            Some(self)
        } else if self.max <= 0 {
            self.neg()
        } else {
            let hi = self.min.checked_neg()?.max(self.max);
            Self::checked(0, hi)
        }
    }

    fn min_with(self, rhs: Self) -> Option<Self> {
        Self::checked(self.min.min(rhs.min), self.max.min(rhs.max))
    }

    fn max_with(self, rhs: Self) -> Option<Self> {
        Self::checked(self.min.max(rhs.min), self.max.max(rhs.max))
    }

    fn floor_div(self, rhs: Self) -> Option<Self> {
        // Magnitude of floor(a / b) for integer b != 0 is bounded by |a| + 1.
        let max_mag = self.min.abs().max(self.max.abs()).checked_add(1)?;
        if rhs.min > 0 {
            let lo = div_floor_i128(self.min, rhs.min).min(div_floor_i128(self.min, rhs.max));
            let hi = div_floor_i128(self.max, rhs.min).max(div_floor_i128(self.max, rhs.max));
            Self::checked(lo, hi)
        } else {
            Self::checked(-max_mag, max_mag)
        }
    }

    fn rem(self, rhs: Self) -> Option<Self> {
        // Remainder magnitude is strictly less than max(|rhs|).
        let b_max = rhs.min.abs().max(rhs.max.abs());
        if b_max == 0 {
            return None;
        }
        let lim = b_max - 1;
        let lo = if self.min < 0 { -lim } else { 0 };
        let hi = if self.max > 0 { lim } else { 0 };
        Self::checked(lo, hi)
    }
}

fn div_floor_i128(a: i128, b: i128) -> i128 {
    let q = a / b;
    let r = a % b;
    if (r > 0 && b < 0) || (r < 0 && b > 0) {
        q - 1
    } else {
        q
    }
}

/// Per-program specialization plan consumed by `emit.rs`.
#[derive(Debug, Default)]
pub(crate) struct IntSpecPlan {
    /// Functions whose `Type::Number` parameters can be specialized to `i64`.
    pub(crate) int_params: HashSet<String>,
    /// Functions whose `Type::Number` return value is proven integer-valued (`i64`).
    pub(crate) int_return: HashSet<String>,
    /// Per-function local variables proven to hold only bounded `i64` integer values.
    pub(crate) int_locals: HashMap<String, HashSet<String>>,
    /// Whether the program calls `atan2` (which observes `-0.0` from `mod`).
    pub(crate) program_uses_atan2: bool,
}

/// Returns `Some(i)` if `n` is a finite exact integer within `[-SAFE_INT_LIMIT, SAFE_INT_LIMIT]`.
pub(crate) fn exact_int_lit(n: f64) -> Option<i64> {
    if n.is_finite()
        && n.fract() == 0.0
        && n >= -(SAFE_INT_LIMIT as f64)
        && n <= (SAFE_INT_LIMIT as f64)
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

    // Collect user-function call graph and callback-referenced functions.
    let mut callees: HashMap<String, HashSet<String>> = HashMap::new();
    let mut callback_fns: HashSet<String> = HashSet::new();
    let mut program_uses_atan2 = false;
    for name in &fn_order {
        let mut set = HashSet::new();
        collect_callees_and_callbacks_stmts(
            fns[name].body,
            &fns,
            &mut set,
            &mut callback_fns,
            &mut program_uses_atan2,
        );
        callees.insert(name.clone(), set);
    }

    let cyclic = find_cyclic_fns(&fn_order, &callees);

    // Structural eligibility: non-entry, non-cyclic, not used as HOF callback,
    // and no While/ForEach loops (ForRange only with small literal bounds).
    let mut struct_ok: HashSet<String> = HashSet::new();
    for name in &fn_order {
        if name == entry || cyclic.contains(name) || callback_fns.contains(name) {
            continue;
        }
        if stmts_structurally_safe_for_int(fns[name].body) {
            struct_ok.insert(name.clone());
        }
    }

    // Collect all direct call sites per callee: callee -> Vec<(caller, args)>.
    let mut callers_of: HashMap<String, Vec<(String, Vec<&Expr>)>> = HashMap::new();
    for name in &fn_order {
        collect_call_sites_stmts(name, fns[name].body, &fns, &mut callers_of);
    }

    // Compute a topological order of non-cyclic functions (callers BEFORE callees
    // for parameter bounds; callees BEFORE callers for return bounds).
    // Iterating to fixpoint converges cleanly on any DAG.
    let mut param_bounds: HashMap<String, Vec<Option<Bounds>>> = HashMap::new();
    let mut ret_bounds: HashMap<String, Bounds> = HashMap::new();
    let mut invalid_params: HashSet<String> = HashSet::new();
    let mut invalid_ret: HashSet<String> = HashSet::new();

    // Initialize every eligible function with no bounds yet; non-eligible functions
    // are permanently invalid for specialization.
    for name in &fn_order {
        if !struct_ok.contains(name) {
            invalid_params.insert(name.clone());
            invalid_ret.insert(name.clone());
        } else {
            if !fns[name].params.iter().any(|p| p.ty == Type::Number)
                || callers_of.get(name).is_none_or(|cs| cs.is_empty())
            {
                invalid_params.insert(name.clone());
            }
            if fns[name].ret != &Type::Number {
                invalid_ret.insert(name.clone());
            }
        }
    }

    // Monotone 3-state (`Pending -> Bounded -> Invalid`) fixpoint over the call DAG:
    // - Parameter bounds widen across all call sites; a call site depending on an
    //   unresolved caller or callee stays `Pending` instead of falsely invalidating.
    // - Return bounds widen across all return expressions; any out-of-range/float/
    //   non-integer path transitions permanently to `Invalid`.
    // - If convergence is not reached within `max_iters`, we fail safe with an empty plan.
    let max_iters = fn_order.len().saturating_mul(6) + 16;
    let mut converged = false;
    let mut params_pending: HashSet<String> = HashSet::new();
    let mut ret_pending: HashSet<String> = HashSet::new();

    for _ in 0..max_iters {
        let mut changed = false;
        params_pending.clear();
        ret_pending.clear();

        // Pass A: propagate call-site argument intervals into callee `param_bounds`.
        for callee in &fn_order {
            if invalid_params.contains(callee) {
                continue;
            }
            let c_info = &fns[callee];
            let Some(sites) = callers_of.get(callee) else {
                invalid_params.insert(callee.clone());
                changed = true;
                continue;
            };
            let mut merged: Vec<Option<Bounds>> = param_bounds
                .get(callee)
                .cloned()
                .unwrap_or_else(|| vec![None; c_info.params.len()]);
            let mut all_ok = true;
            let mut had_pending = false;

            for (caller, args) in sites {
                if args.len() != c_info.params.len() {
                    all_ok = false;
                    break;
                }
                if !invalid_params.contains(caller) && !param_bounds.contains_key(caller) {
                    had_pending = true;
                    continue;
                }
                let (caller_env, caller_pending) = infer_local_bounds(
                    fns[caller].params,
                    fns[caller].body,
                    param_bounds.get(caller),
                    &invalid_params,
                    caller,
                    &ret_bounds,
                    &invalid_ret,
                    &struct_ok,
                    program_uses_atan2,
                );
                for (i, (arg, p)) in args.iter().zip(c_info.params.iter()).enumerate() {
                    if p.ty != Type::Number {
                        continue;
                    }
                    match eval_expr_bounds(
                        arg,
                        &caller_env,
                        &caller_pending,
                        &ret_bounds,
                        &invalid_ret,
                        &struct_ok,
                        program_uses_atan2,
                    ) {
                        BoundState::Bounded(ab) => {
                            merged[i] = match merged[i] {
                                None => Some(ab),
                                Some(prev) => match prev.join(ab) {
                                    Some(j) => Some(j),
                                    None => {
                                        all_ok = false;
                                        break;
                                    }
                                },
                            };
                        }
                        BoundState::Pending => {
                            had_pending = true;
                        }
                        BoundState::Invalid => {
                            all_ok = false;
                            break;
                        }
                    }
                }
                if !all_ok {
                    break;
                }
            }

            if !all_ok {
                invalid_params.insert(callee.clone());
                param_bounds.remove(callee);
                changed = true;
            } else {
                if had_pending {
                    params_pending.insert(callee.clone());
                }
                let all_num_have_bound = c_info
                    .params
                    .iter()
                    .enumerate()
                    .all(|(i, p)| p.ty != Type::Number || merged[i].is_some());
                if all_num_have_bound && param_bounds.get(callee) != Some(&merged) {
                    param_bounds.insert(callee.clone(), merged);
                    changed = true;
                }
            }
        }

        // Pass B: compute return bounds for each candidate function.
        for name in &fn_order {
            if invalid_ret.contains(name) {
                continue;
            }
            let info = &fns[name];
            if !invalid_params.contains(name) && !param_bounds.contains_key(name) {
                ret_pending.insert(name.clone());
                continue;
            }
            let (env, pending_vars) = infer_local_bounds(
                info.params,
                info.body,
                param_bounds.get(name),
                &invalid_params,
                name,
                &ret_bounds,
                &invalid_ret,
                &struct_ok,
                program_uses_atan2,
            );
            match eval_stmts_return_bounds(
                info.body,
                &env,
                &pending_vars,
                &ret_bounds,
                &invalid_ret,
                &struct_ok,
                true,
                program_uses_atan2,
            ) {
                (BoundState::Bounded(rb), has_any) if has_any => {
                    let widened = match ret_bounds.get(name).copied() {
                        None => Some(rb),
                        Some(prev) => prev.join(rb),
                    };
                    match widened {
                        Some(w) => {
                            if ret_bounds.get(name) != Some(&w) {
                                ret_bounds.insert(name.clone(), w);
                                changed = true;
                            }
                        }
                        None => {
                            invalid_ret.insert(name.clone());
                            ret_bounds.remove(name);
                            changed = true;
                        }
                    }
                }
                (BoundState::Pending, true) => {
                    ret_pending.insert(name.clone());
                }
                _ => {
                    invalid_ret.insert(name.clone());
                    ret_bounds.remove(name);
                    changed = true;
                }
            }
        }

        if !changed {
            converged = true;
            break;
        }
    }

    if !converged {
        return IntSpecPlan {
            program_uses_atan2,
            ..IntSpecPlan::default()
        };
    }

    let int_params: HashSet<String> = fn_order
        .iter()
        .filter(|n| {
            !invalid_params.contains(*n)
                && !params_pending.contains(*n)
                && param_bounds.contains_key(*n)
        })
        .cloned()
        .collect();

    let int_return: HashSet<String> = fn_order
        .iter()
        .filter(|n| {
            !invalid_ret.contains(*n) && !ret_pending.contains(*n) && ret_bounds.contains_key(*n)
        })
        .cloned()
        .collect();

    // Compute per-function integer-local sets for all functions (including `entry`
    // so literal-bound loop helpers stay `i64` when feeding `i64` callees).
    let mut int_locals: HashMap<String, HashSet<String>> = HashMap::new();
    let final_invalid_params: HashSet<String> = fn_order
        .iter()
        .filter(|n| !int_params.contains(*n))
        .cloned()
        .collect();
    let final_invalid_ret: HashSet<String> = fn_order
        .iter()
        .filter(|n| !int_return.contains(*n))
        .cloned()
        .collect();
    let empty_struct: HashSet<String> = HashSet::new();
    for name in &fn_order {
        if struct_ok.contains(name) || name == entry {
            let info = &fns[name];
            let (env, _) = infer_local_bounds(
                info.params,
                info.body,
                param_bounds.get(name),
                &final_invalid_params,
                name,
                &ret_bounds,
                &final_invalid_ret,
                &empty_struct,
                program_uses_atan2,
            );
            int_locals.insert(name.clone(), env.into_keys().collect());
        }
    }

    IntSpecPlan {
        int_params,
        int_return,
        int_locals,
        program_uses_atan2,
    }
}

#[allow(clippy::too_many_arguments)]
fn infer_local_bounds(
    params: &[crate::ast::Param],
    body: &[Spanned<Stmt>],
    fn_param_bounds: Option<&Vec<Option<Bounds>>>,
    invalid_params: &HashSet<String>,
    fn_name: &str,
    ret_bounds: &HashMap<String, Bounds>,
    invalid_ret: &HashSet<String>,
    struct_ok: &HashSet<String>,
    program_uses_atan2: bool,
) -> (HashMap<String, Bounds>, HashSet<String>) {
    let mut var_bounds: HashMap<String, Bounds> = HashMap::new();
    let mut pending_vars: HashSet<String> = HashSet::new();
    let mut non_int_vars: HashSet<String> = HashSet::new();

    if !invalid_params.contains(fn_name)
        && let Some(pbounds) = fn_param_bounds
    {
        for (p, pb) in params.iter().zip(pbounds.iter()) {
            if p.ty == Type::Number
                && let Some(b) = pb
            {
                var_bounds.insert(p.name.clone(), *b);
            } else {
                non_int_vars.insert(p.name.clone());
            }
        }
    } else {
        for p in params {
            non_int_vars.insert(p.name.clone());
        }
    }

    collect_for_range_bounds(body, &mut var_bounds, &mut non_int_vars);

    // Fixpoint over `Stmt::Let` assignments (capped so loops/reassignments cannot diverge).
    for _ in 0..32 {
        let mut changed = false;
        scan_let_bounds(
            body,
            ret_bounds,
            invalid_ret,
            struct_ok,
            program_uses_atan2,
            &mut var_bounds,
            &mut pending_vars,
            &mut non_int_vars,
            &mut changed,
        );
        if !changed {
            break;
        }
    }

    let final_bounds = var_bounds
        .into_iter()
        .filter(|(k, _)| !non_int_vars.contains(k) && !pending_vars.contains(k))
        .collect();
    let final_pending = pending_vars
        .into_iter()
        .filter(|k| !non_int_vars.contains(k))
        .collect();
    (final_bounds, final_pending)
}

fn collect_for_range_bounds(
    stmts: &[Spanned<Stmt>],
    var_bounds: &mut HashMap<String, Bounds>,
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
                if let (Expr::Literal(Literal::Number(a)), Expr::Literal(Literal::Number(b))) =
                    (start, end)
                    && is_small_int_lit(*a)
                    && is_small_int_lit(*b)
                {
                    let lo = *a as i128;
                    let hi = (*b as i128).saturating_sub(1).max(lo);
                    if let Some(nb) = Bounds::checked(lo, hi) {
                        match var_bounds.get(binding).copied() {
                            None => {
                                var_bounds.insert(binding.clone(), nb);
                            }
                            Some(prev) => {
                                if let Some(j) = prev.join(nb) {
                                    var_bounds.insert(binding.clone(), j);
                                } else {
                                    non_int_vars.insert(binding.clone());
                                }
                            }
                        }
                    } else {
                        non_int_vars.insert(binding.clone());
                    }
                } else {
                    non_int_vars.insert(binding.clone());
                }
                collect_for_range_bounds(body, var_bounds, non_int_vars);
            }
            Stmt::ForRange { binding, body, .. } | Stmt::ForEach { binding, body, .. } => {
                non_int_vars.insert(binding.clone());
                collect_for_range_bounds(body, var_bounds, non_int_vars);
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                collect_for_range_bounds(body, var_bounds, non_int_vars);
                if let Some(eb) = else_body {
                    collect_for_range_bounds(eb, var_bounds, non_int_vars);
                }
            }
            Stmt::While { body, .. } => {
                // Any variable assigned inside a while loop is unbounded.
                mark_all_assigned_non_int(body, non_int_vars);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    collect_for_range_bounds(&a.body, var_bounds, non_int_vars);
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

fn mark_all_assigned_non_int(stmts: &[Spanned<Stmt>], non_int_vars: &mut HashSet<String>) {
    for s in stmts {
        match &s.node {
            Stmt::Let { name, .. } => {
                non_int_vars.insert(name.clone());
            }
            Stmt::Destructure { bindings, .. } => {
                for b in bindings {
                    non_int_vars.insert(b.clone());
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                mark_all_assigned_non_int(body, non_int_vars);
                if let Some(eb) = else_body {
                    mark_all_assigned_non_int(eb, non_int_vars);
                }
            }
            Stmt::ForRange { binding, body, .. } | Stmt::ForEach { binding, body, .. } => {
                non_int_vars.insert(binding.clone());
                mark_all_assigned_non_int(body, non_int_vars);
            }
            Stmt::While { body, .. } => mark_all_assigned_non_int(body, non_int_vars),
            Stmt::Match { arms, .. } => {
                for a in arms {
                    mark_all_assigned_non_int(&a.body, non_int_vars);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_let_bounds(
    stmts: &[Spanned<Stmt>],
    ret_bounds: &HashMap<String, Bounds>,
    invalid_ret: &HashSet<String>,
    struct_ok: &HashSet<String>,
    program_uses_atan2: bool,
    var_bounds: &mut HashMap<String, Bounds>,
    pending_vars: &mut HashSet<String>,
    non_int_vars: &mut HashSet<String>,
    changed: &mut bool,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { name, value } => {
                if non_int_vars.contains(name) {
                    continue;
                }
                let active: HashMap<String, Bounds> = var_bounds
                    .iter()
                    .filter(|(k, _)| !non_int_vars.contains(*k) && !pending_vars.contains(*k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect();
                match eval_expr_bounds(
                    value,
                    &active,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                ) {
                    BoundState::Bounded(nb) => {
                        if pending_vars.remove(name) {
                            *changed = true;
                        }
                        match var_bounds.get(name).copied() {
                            None => {
                                var_bounds.insert(name.clone(), nb);
                                *changed = true;
                            }
                            Some(prev) => {
                                if let Some(j) = prev.join(nb) {
                                    if j != prev {
                                        var_bounds.insert(name.clone(), j);
                                        *changed = true;
                                    }
                                } else if non_int_vars.insert(name.clone()) {
                                    *changed = true;
                                }
                            }
                        }
                    }
                    BoundState::Pending => {
                        if pending_vars.insert(name.clone()) {
                            *changed = true;
                        }
                    }
                    BoundState::Invalid => {
                        pending_vars.remove(name);
                        if non_int_vars.insert(name.clone()) {
                            *changed = true;
                        }
                    }
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                scan_let_bounds(
                    body,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                    var_bounds,
                    pending_vars,
                    non_int_vars,
                    changed,
                );
                if let Some(eb) = else_body {
                    scan_let_bounds(
                        eb,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                        var_bounds,
                        pending_vars,
                        non_int_vars,
                        changed,
                    );
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } => {
                scan_let_bounds_in_loop(
                    body,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                    var_bounds,
                    pending_vars,
                    non_int_vars,
                    changed,
                );
            }
            Stmt::While { body, .. } => {
                mark_all_assigned_non_int(body, non_int_vars);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    scan_let_bounds(
                        &a.body,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                        var_bounds,
                        pending_vars,
                        non_int_vars,
                        changed,
                    );
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_let_bounds_in_loop(
    stmts: &[Spanned<Stmt>],
    ret_bounds: &HashMap<String, Bounds>,
    invalid_ret: &HashSet<String>,
    struct_ok: &HashSet<String>,
    program_uses_atan2: bool,
    var_bounds: &mut HashMap<String, Bounds>,
    pending_vars: &mut HashSet<String>,
    non_int_vars: &mut HashSet<String>,
    changed: &mut bool,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { name, value } => {
                if non_int_vars.contains(name) {
                    continue;
                }
                if expr_refs_var_name(value, name) {
                    pending_vars.remove(name);
                    if non_int_vars.insert(name.clone()) {
                        *changed = true;
                    }
                    continue;
                }
                let active: HashMap<String, Bounds> = var_bounds
                    .iter()
                    .filter(|(k, _)| !non_int_vars.contains(*k) && !pending_vars.contains(*k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect();
                match eval_expr_bounds(
                    value,
                    &active,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                ) {
                    BoundState::Bounded(nb) => {
                        if pending_vars.remove(name) {
                            *changed = true;
                        }
                        match var_bounds.get(name).copied() {
                            None => {
                                var_bounds.insert(name.clone(), nb);
                                *changed = true;
                            }
                            Some(prev) => {
                                if let Some(j) = prev.join(nb) {
                                    if j != prev {
                                        var_bounds.insert(name.clone(), j);
                                        *changed = true;
                                    }
                                } else if non_int_vars.insert(name.clone()) {
                                    *changed = true;
                                }
                            }
                        }
                    }
                    BoundState::Pending => {
                        if pending_vars.insert(name.clone()) {
                            *changed = true;
                        }
                    }
                    BoundState::Invalid => {
                        pending_vars.remove(name);
                        if non_int_vars.insert(name.clone()) {
                            *changed = true;
                        }
                    }
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                scan_let_bounds_in_loop(
                    body,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                    var_bounds,
                    pending_vars,
                    non_int_vars,
                    changed,
                );
                if let Some(eb) = else_body {
                    scan_let_bounds_in_loop(
                        eb,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                        var_bounds,
                        pending_vars,
                        non_int_vars,
                        changed,
                    );
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } => {
                scan_let_bounds_in_loop(
                    body,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                    var_bounds,
                    pending_vars,
                    non_int_vars,
                    changed,
                );
            }
            Stmt::While { body, .. } => {
                mark_all_assigned_non_int(body, non_int_vars);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    scan_let_bounds_in_loop(
                        &a.body,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                        var_bounds,
                        pending_vars,
                        non_int_vars,
                        changed,
                    );
                }
            }
            _ => {}
        }
    }
}

fn expr_refs_var_name(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Ref(n) => n == name,
        Expr::Call { args, .. } | Expr::List(args) | Expr::MakeClosure { captures: args, .. } => {
            args.iter().any(|a| expr_refs_var_name(a, name))
        }
        Expr::BinOp { left, right, .. } => {
            expr_refs_var_name(left, name) || expr_refs_var_name(right, name)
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
        | Expr::Panic(operand) => expr_refs_var_name(operand, name),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_refs_var_name(condition, name)
                || expr_refs_var_name(then_expr, name)
                || expr_refs_var_name(else_expr, name)
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, e)| expr_refs_var_name(e, name))
        }
        Expr::With { object, updates } => {
            expr_refs_var_name(object, name)
                || updates.iter().any(|(_, e)| expr_refs_var_name(e, name))
        }
        Expr::NilCoalesce { value, default } => {
            expr_refs_var_name(value, name) || expr_refs_var_name(default, name)
        }
        Expr::Match { subject, arms } => {
            subject
                .as_ref()
                .is_some_and(|s| expr_refs_var_name(s, name))
                || arms.iter().any(|a| {
                    a.body.iter().any(|st| match &st.node {
                        Stmt::Expr(e) | Stmt::Return(e) | Stmt::Let { value: e, .. } => {
                            expr_refs_var_name(e, name)
                        }
                        _ => false,
                    })
                })
        }
        Expr::Literal(_) => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_expr_bounds(
    expr: &Expr,
    env: &HashMap<String, Bounds>,
    pending_vars: &HashSet<String>,
    ret_bounds: &HashMap<String, Bounds>,
    invalid_ret: &HashSet<String>,
    struct_ok: &HashSet<String>,
    program_uses_atan2: bool,
) -> BoundState {
    match expr {
        Expr::Literal(Literal::Number(n)) => {
            match exact_int_lit(*n).and_then(|v| Bounds::point(v as i128)) {
                Some(b) => BoundState::Bounded(b),
                None => BoundState::Invalid,
            }
        }
        Expr::Ref(name) => {
            if let Some(&b) = env.get(name) {
                BoundState::Bounded(b)
            } else if pending_vars.contains(name) {
                BoundState::Pending
            } else {
                BoundState::Invalid
            }
        }
        Expr::UnaryOp {
            op: UnaryOp::Negate,
            operand,
        } => eval_expr_bounds(
            operand,
            env,
            pending_vars,
            ret_bounds,
            invalid_ret,
            struct_ok,
            program_uses_atan2,
        )
        .map1(Bounds::neg),
        Expr::BinOp { op, left, right } => {
            let lb = eval_expr_bounds(
                left,
                env,
                pending_vars,
                ret_bounds,
                invalid_ret,
                struct_ok,
                program_uses_atan2,
            );
            let rb = eval_expr_bounds(
                right,
                env,
                pending_vars,
                ret_bounds,
                invalid_ret,
                struct_ok,
                program_uses_atan2,
            );
            match op {
                BinOp::Add => lb.map2(rb, Bounds::add),
                BinOp::Subtract => lb.map2(rb, Bounds::sub),
                BinOp::Multiply => lb.map2(rb, Bounds::mul),
                BinOp::FloorDiv => lb.map2(rb, Bounds::floor_div),
                _ => BoundState::Invalid,
            }
        }
        Expr::Ternary {
            then_expr,
            else_expr,
            ..
        } => {
            let tb = eval_expr_bounds(
                then_expr,
                env,
                pending_vars,
                ret_bounds,
                invalid_ret,
                struct_ok,
                program_uses_atan2,
            );
            let eb = eval_expr_bounds(
                else_expr,
                env,
                pending_vars,
                ret_bounds,
                invalid_ret,
                struct_ok,
                program_uses_atan2,
            );
            tb.map2(eb, Bounds::join)
        }
        Expr::Call {
            function,
            args,
            unwrap,
        } => {
            if *unwrap != UnwrapMode::None {
                return BoundState::Invalid;
            }
            if !invalid_ret.contains(function) {
                if let Some(&rb) = ret_bounds.get(function) {
                    return BoundState::Bounded(rb);
                }
                if struct_ok.contains(function) {
                    return BoundState::Pending;
                }
            }
            match (function.as_str(), args.len()) {
                ("abs", 1) => eval_expr_bounds(
                    &args[0],
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                )
                .map1(Bounds::abs),
                ("neg", 1) => eval_expr_bounds(
                    &args[0],
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                )
                .map1(Bounds::neg),
                ("flr" | "cel" | "rou", 1) => eval_expr_bounds(
                    &args[0],
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                ),
                ("min", 2) => {
                    let a = eval_expr_bounds(
                        &args[0],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    let b = eval_expr_bounds(
                        &args[1],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    a.map2(b, Bounds::min_with)
                }
                ("max", 2) => {
                    let a = eval_expr_bounds(
                        &args[0],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    let b = eval_expr_bounds(
                        &args[1],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    a.map2(b, Bounds::max_with)
                }
                ("mod", 2) => {
                    // When `atan2` exists in the program, exclude `mod` from integer
                    // return/variable specialization so `-0.0` sign bit is never lost.
                    if program_uses_atan2 {
                        return BoundState::Invalid;
                    }
                    let a = eval_expr_bounds(
                        &args[0],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    let b = eval_expr_bounds(
                        &args[1],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    a.map2(b, Bounds::rem)
                }
                ("clamp", 3) => {
                    let x = eval_expr_bounds(
                        &args[0],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    let lo = eval_expr_bounds(
                        &args[1],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    let hi = eval_expr_bounds(
                        &args[2],
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        program_uses_atan2,
                    );
                    x.map2(hi, Bounds::min_with).map2(lo, Bounds::max_with)
                }
                _ => BoundState::Invalid,
            }
        }
        _ => BoundState::Invalid,
    }
}

/// Returns `(state, found_any_return_expr)`:
/// - `BoundState::Invalid` if any return path is non-integer / out-of-bounds
/// - `BoundState::Pending` if any return path depends on an unresolved callee/local
/// - `BoundState::Bounded(b)` if all found return paths are bounded within `b`
#[allow(clippy::too_many_arguments)]
fn eval_stmts_return_bounds(
    stmts: &[Spanned<Stmt>],
    env: &HashMap<String, Bounds>,
    pending_vars: &HashSet<String>,
    ret_bounds: &HashMap<String, Bounds>,
    invalid_ret: &HashSet<String>,
    struct_ok: &HashSet<String>,
    is_tail: bool,
    program_uses_atan2: bool,
) -> (BoundState, bool) {
    if stmts.is_empty() {
        return (BoundState::Pending, false);
    }
    let mut acc = BoundState::Pending;
    let mut found_any = false;
    let mut any_pending = false;
    let mut merge = |st: BoundState, has: bool| {
        if !has {
            return;
        }
        found_any = true;
        if st == BoundState::Pending {
            any_pending = true;
        }
        acc = acc.join(st);
    };

    let last_idx = stmts.len() - 1;
    for (idx, s) in stmts.iter().enumerate() {
        let stmt_tail = is_tail && idx == last_idx;
        match &s.node {
            Stmt::Return(e) => {
                let st = eval_expr_bounds(
                    e,
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                );
                merge(st, true);
            }
            Stmt::Expr(e) if stmt_tail => {
                let st = eval_expr_bounds(
                    e,
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                );
                merge(st, true);
            }
            Stmt::Let { value, .. } if stmt_tail => {
                let st = eval_expr_bounds(
                    value,
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    program_uses_atan2,
                );
                merge(st, true);
            }
            Stmt::Guard {
                body,
                else_body,
                braceless,
                ..
            } => {
                let inner_tail = *braceless || stmt_tail;
                let (st, has) = eval_stmts_return_bounds(
                    body,
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    inner_tail,
                    program_uses_atan2,
                );
                merge(st, has);
                if let Some(eb) = else_body {
                    let (st2, has2) = eval_stmts_return_bounds(
                        eb,
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        stmt_tail,
                        program_uses_atan2,
                    );
                    merge(st2, has2);
                }
            }
            Stmt::ForRange { body, .. } | Stmt::ForEach { body, .. } | Stmt::While { body, .. } => {
                let (st, has) = eval_stmts_return_bounds(
                    body,
                    env,
                    pending_vars,
                    ret_bounds,
                    invalid_ret,
                    struct_ok,
                    stmt_tail,
                    program_uses_atan2,
                );
                merge(st, has);
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    let (st, has) = eval_stmts_return_bounds(
                        &a.body,
                        env,
                        pending_vars,
                        ret_bounds,
                        invalid_ret,
                        struct_ok,
                        stmt_tail,
                        program_uses_atan2,
                    );
                    merge(st, has);
                }
            }
            _ => {}
        }
    }
    if acc == BoundState::Invalid {
        (BoundState::Invalid, found_any)
    } else if any_pending {
        (BoundState::Pending, found_any)
    } else {
        (acc, found_any)
    }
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

fn collect_callees_and_callbacks_stmts<T>(
    stmts: &[Spanned<Stmt>],
    fns: &HashMap<String, T>,
    callees_out: &mut HashSet<String>,
    callbacks_out: &mut HashSet<String>,
    uses_atan2: &mut bool,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value)
            | Stmt::Destructure { value, .. } => collect_callees_and_callbacks_expr(
                value,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            ),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                collect_callees_and_callbacks_expr(
                    condition,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                collect_callees_and_callbacks_stmts(
                    body,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                if let Some(eb) = else_body {
                    collect_callees_and_callbacks_stmts(
                        eb,
                        fns,
                        callees_out,
                        callbacks_out,
                        uses_atan2,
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
                collect_callees_and_callbacks_expr(
                    start,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                collect_callees_and_callbacks_expr(
                    end,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                if let Some(st) = step {
                    collect_callees_and_callbacks_expr(
                        st,
                        fns,
                        callees_out,
                        callbacks_out,
                        uses_atan2,
                    );
                }
                collect_callees_and_callbacks_stmts(
                    body,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                collect_callees_and_callbacks_expr(
                    collection,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                collect_callees_and_callbacks_stmts(
                    body,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
            }
            Stmt::While { condition, body } => {
                collect_callees_and_callbacks_expr(
                    condition,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
                collect_callees_and_callbacks_stmts(
                    body,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
            }
            Stmt::Match { subject, arms } => {
                if let Some(sub) = subject {
                    collect_callees_and_callbacks_expr(
                        sub,
                        fns,
                        callees_out,
                        callbacks_out,
                        uses_atan2,
                    );
                }
                for a in arms {
                    collect_callees_and_callbacks_stmts(
                        &a.body,
                        fns,
                        callees_out,
                        callbacks_out,
                        uses_atan2,
                    );
                }
            }
            Stmt::Break(opt) => {
                if let Some(e) = opt {
                    collect_callees_and_callbacks_expr(
                        e,
                        fns,
                        callees_out,
                        callbacks_out,
                        uses_atan2,
                    );
                }
            }
            Stmt::Defer { expr, .. } => collect_callees_and_callbacks_expr(
                expr,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            ),
            Stmt::Continue => {}
        }
    }
}

fn collect_callees_and_callbacks_expr<T>(
    expr: &Expr,
    fns: &HashMap<String, T>,
    callees_out: &mut HashSet<String>,
    callbacks_out: &mut HashSet<String>,
    uses_atan2: &mut bool,
) {
    match expr {
        Expr::Call { function, args, .. } => {
            if function == "atan2" {
                *uses_atan2 = true;
            }
            if fns.contains_key(function) {
                callees_out.insert(function.clone());
            }
            for a in args {
                collect_callees_and_callbacks_expr(a, fns, callees_out, callbacks_out, uses_atan2);
            }
        }
        Expr::MakeClosure { fn_name, captures } => {
            if fns.contains_key(fn_name) {
                callees_out.insert(fn_name.clone());
                callbacks_out.insert(fn_name.clone());
            }
            for c in captures {
                collect_callees_and_callbacks_expr(c, fns, callees_out, callbacks_out, uses_atan2);
            }
        }
        Expr::Ref(name) => {
            if fns.contains_key(name) {
                callees_out.insert(name.clone());
                callbacks_out.insert(name.clone());
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_callees_and_callbacks_expr(left, fns, callees_out, callbacks_out, uses_atan2);
            collect_callees_and_callbacks_expr(right, fns, callees_out, callbacks_out, uses_atan2);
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
            collect_callees_and_callbacks_expr(operand, fns, callees_out, callbacks_out, uses_atan2)
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_callees_and_callbacks_expr(
                condition,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            );
            collect_callees_and_callbacks_expr(
                then_expr,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            );
            collect_callees_and_callbacks_expr(
                else_expr,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            );
        }
        Expr::List(items) => {
            for i in items {
                collect_callees_and_callbacks_expr(i, fns, callees_out, callbacks_out, uses_atan2);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, e) in fields {
                collect_callees_and_callbacks_expr(e, fns, callees_out, callbacks_out, uses_atan2);
            }
        }
        Expr::With { object, updates } => {
            collect_callees_and_callbacks_expr(object, fns, callees_out, callbacks_out, uses_atan2);
            for (_, e) in updates {
                collect_callees_and_callbacks_expr(e, fns, callees_out, callbacks_out, uses_atan2);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_callees_and_callbacks_expr(value, fns, callees_out, callbacks_out, uses_atan2);
            collect_callees_and_callbacks_expr(
                default,
                fns,
                callees_out,
                callbacks_out,
                uses_atan2,
            );
        }
        Expr::Match { subject, arms } => {
            if let Some(sub) = subject {
                collect_callees_and_callbacks_expr(
                    sub,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
            }
            for a in arms {
                collect_callees_and_callbacks_stmts(
                    &a.body,
                    fns,
                    callees_out,
                    callbacks_out,
                    uses_atan2,
                );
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

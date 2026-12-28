//! Tier 3 opt-in SMT-LIB2 verification-condition generator and Z3 hybrid prover.
//!
//! Translates `ilo` functions (`req`, `ens`, `let`, `if`/guard path conditions,
//! arithmetic, comparisons, boolean ops, `abs`/`min`/`max`/`clamp`/`len`, and
//! callee `ens` summaries) into real SMT-LIB2 (`QF_LRA` / `QF_NRA`) verification
//! conditions.
//!
//! Used by `ilo prove <file> [--smt2] [--solver auto|none|z3] [--timeout-ms N]`
//! and the `ilo_prove` MCP tool.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ast::{BinOp, Decl, Expr, Literal, Param, Program, Spanned, Stmt, Type, UnaryOp};
use crate::interval::{ContractObligation, format_contract_expr};

/// External SMT solver selection mode for `ilo prove`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SolverMode {
    /// Use `z3` automatically if it is found on `PATH`, otherwise interval-only.
    #[default]
    Auto,
    /// Never invoke an external solver (pure interval abstract interpreter only).
    None,
    /// Require `z3` on `PATH` (errors if unavailable).
    Z3,
}

impl SolverMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "none" => Ok(Self::None),
            "z3" => Ok(Self::Z3),
            other => Err(format!(
                "invalid --solver value '{other}': expected one of auto, none, z3"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Z3 => "z3",
        }
    }
}

/// Enriched obligation record returned by `ilo prove` and `ilo_prove` MCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofObligation {
    pub function: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub expr: String,
    /// One of: `"proved"`, `"proved-smt"`, `"counterexample"`, `"runtime-checked"`.
    pub status: String,
    pub reason: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smt2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<BTreeMap<String, String>>,
}

/// Complete hybrid proof report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProveReport {
    pub ok: bool,
    pub solver: String,
    pub proved: usize,
    pub proved_interval: usize,
    pub proved_smt: usize,
    pub counterexamples: usize,
    pub unproved: usize,
    pub obligations: Vec<ProofObligation>,
}

/// Outcome of running an external SMT solver on a single VC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmtOutcome {
    Proved,
    Counterexample(BTreeMap<String, String>),
    Unknown(String),
}

/// A generated SMT-LIB2 verification condition for a single obligation.
#[derive(Debug, Clone)]
pub struct VerificationCondition {
    pub function: String,
    pub kind: String,
    pub target: Option<String>,
    pub expr: String,
    pub smt2: String,
    pub param_map: Vec<(String, String)>, // (smt_name, original_ilo_name)
}

#[derive(Clone)]
struct FnSigInfo<'a> {
    params: &'a [Param],
    precondition: Option<&'a Expr>,
    postcondition: Option<&'a Expr>,
}

/// Check whether `z3` is executable on `PATH`.
pub fn z3_available() -> bool {
    Command::new("z3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Sanitize an `ilo` identifier for SMT-LIB2.
fn smt_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push_str("v_");
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

fn smt_sort(ty: &Type) -> Option<&'static str> {
    match ty {
        Type::Number | Type::U32 | Type::U64 | Type::I64 => Some("Real"),
        Type::Bool => Some("Bool"),
        _ => None,
    }
}

fn format_real(n: f64) -> Option<String> {
    if !n.is_finite() {
        return None;
    }
    if n < 0.0 {
        let abs = -n;
        if abs.fract() == 0.0 {
            Some(format!("(- {:.1})", abs))
        } else {
            Some(format!("(- {})", abs))
        }
    } else if n.fract() == 0.0 {
        Some(format!("{:.1}", n))
    } else {
        Some(format!("{}", n))
    }
}

fn is_numeric_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(Literal::Number(_)) => true,
        Expr::UnaryOp {
            op: UnaryOp::Negate,
            operand,
        } => is_numeric_literal(operand),
        _ => false,
    }
}

/// Symbolic translation context for a single function.
struct FnSmtBuilder<'a> {
    fn_name: String,
    fn_sigs: &'a HashMap<String, FnSigInfo<'a>>,
    declarations: Vec<String>,
    assumptions: Vec<String>,
    param_map: Vec<(String, String)>,
    env: HashMap<String, String>,
    fresh_counter: usize,
    uses_nonlinear: bool,
    call_vcs: Vec<VerificationCondition>,
}

impl<'a> FnSmtBuilder<'a> {
    fn new(
        fn_name: &str,
        params: &[Param],
        precondition: Option<&Expr>,
        fn_sigs: &'a HashMap<String, FnSigInfo<'a>>,
    ) -> Self {
        let mut builder = Self {
            fn_name: fn_name.to_string(),
            fn_sigs,
            declarations: Vec::new(),
            assumptions: Vec::new(),
            param_map: Vec::new(),
            env: HashMap::new(),
            fresh_counter: 0,
            uses_nonlinear: false,
            call_vcs: Vec::new(),
        };

        for p in params {
            if let Some(sort) = smt_sort(&p.ty) {
                let sym = smt_ident(&p.name);
                builder
                    .declarations
                    .push(format!("(declare-const {} {})", sym, sort));
                builder.param_map.push((sym.clone(), p.name.clone()));
                builder.env.insert(p.name.clone(), sym);
            }
        }

        if let Some(req) = precondition
            && let Some(req_smt) = builder.translate_expr(req, None)
        {
            builder.assumptions.push(format!("(assert {})", req_smt));
        }

        builder
    }

    fn fresh_const(&mut self, prefix: &str, sort: &str) -> String {
        self.fresh_counter += 1;
        let name = format!("__{}_{}", prefix, self.fresh_counter);
        self.declarations
            .push(format!("(declare-const {} {})", name, sort));
        name
    }

    fn render_vc(
        &self,
        kind: &str,
        target: Option<String>,
        expr_text: String,
        goal_smt: &str,
    ) -> VerificationCondition {
        let logic = if self.uses_nonlinear {
            "QF_NRA"
        } else {
            "QF_LRA"
        };
        let mut lines = Vec::new();
        lines.push(format!(
            "; ilo prove VC: fn={} kind={} expr={}",
            self.fn_name, kind, expr_text
        ));
        lines.push(format!("(set-logic {})", logic));
        for d in &self.declarations {
            lines.push(d.clone());
        }
        for a in &self.assumptions {
            lines.push(a.clone());
        }
        lines.push(format!("; negated goal (unsat => proved): {}", expr_text));
        lines.push(format!("(assert (not {}))", goal_smt));
        lines.push("(check-sat)".to_string());
        lines.push("(get-model)".to_string());
        lines.push("(exit)".to_string());

        VerificationCondition {
            function: self.fn_name.clone(),
            kind: kind.to_string(),
            target,
            expr: expr_text,
            smt2: lines.join("\n"),
            param_map: self.param_map.clone(),
        }
    }

    /// Translate an expression in the current symbolic environment.
    /// If `path_cond` is `Some`, call-site `req` obligations encountered in the
    /// expression are recorded as VCs under `path_cond`.
    fn translate_expr(&mut self, expr: &Expr, path_cond: Option<&str>) -> Option<String> {
        match expr {
            Expr::Literal(Literal::Number(n)) => format_real(*n),
            Expr::Literal(Literal::Bool(b)) => Some(if *b { "true" } else { "false" }.to_string()),
            Expr::Literal(Literal::Text(_)) | Expr::Literal(Literal::Nil) => None,

            Expr::Ref(name) => self.env.get(name).cloned(),

            Expr::UnaryOp { op, operand } => {
                let inner = self.translate_expr(operand, path_cond)?;
                match op {
                    UnaryOp::Negate => Some(format!("(- {})", inner)),
                    UnaryOp::Not => Some(format!("(not {})", inner)),
                }
            }

            Expr::BinOp { op, left, right } => {
                let l = self.translate_expr(left, path_cond)?;
                let r = self.translate_expr(right, path_cond)?;
                match op {
                    BinOp::Add => Some(format!("(+ {} {})", l, r)),
                    BinOp::Subtract => Some(format!("(- {} {})", l, r)),
                    BinOp::Multiply => {
                        if !is_numeric_literal(left) && !is_numeric_literal(right) {
                            self.uses_nonlinear = true;
                        }
                        Some(format!("(* {} {})", l, r))
                    }
                    BinOp::Divide => {
                        if !is_numeric_literal(right) {
                            self.uses_nonlinear = true;
                        }
                        Some(format!("(/ {} {})", l, r))
                    }
                    BinOp::Equals => Some(format!("(= {} {})", l, r)),
                    BinOp::NotEquals => Some(format!("(not (= {} {}))", l, r)),
                    BinOp::GreaterThan => Some(format!("(> {} {})", l, r)),
                    BinOp::LessThan => Some(format!("(< {} {})", l, r)),
                    BinOp::GreaterOrEqual => Some(format!("(>= {} {})", l, r)),
                    BinOp::LessOrEqual => Some(format!("(<= {} {})", l, r)),
                    BinOp::And => Some(format!("(and {} {})", l, r)),
                    BinOp::Or => Some(format!("(or {} {})", l, r)),
                    BinOp::Append => None,
                }
            }

            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let c = self.translate_expr(condition, path_cond)?;
                let then_pc = combine_and(path_cond, &c);
                let else_pc = combine_and(path_cond, &format!("(not {})", c));
                let t = self.translate_expr(then_expr, Some(&then_pc))?;
                let e = self.translate_expr(else_expr, Some(&else_pc))?;
                Some(format!("(ite {} {} {})", c, t, e))
            }

            Expr::Call { function, args, .. } => {
                // Builtin pure numeric summaries
                match function.as_str() {
                    "abs" if args.len() == 1 => {
                        let x = self.translate_expr(&args[0], path_cond)?;
                        return Some(format!("(ite (< {} 0.0) (- {}) {})", x, x, x));
                    }
                    "min" if args.len() == 2 => {
                        let a = self.translate_expr(&args[0], path_cond)?;
                        let b = self.translate_expr(&args[1], path_cond)?;
                        return Some(format!("(ite (<= {} {}) {} {})", a, b, a, b));
                    }
                    "max" if args.len() == 2 => {
                        let a = self.translate_expr(&args[0], path_cond)?;
                        let b = self.translate_expr(&args[1], path_cond)?;
                        return Some(format!("(ite (>= {} {}) {} {})", a, b, a, b));
                    }
                    "clamp" if args.len() == 3 => {
                        let x = self.translate_expr(&args[0], path_cond)?;
                        let lo = self.translate_expr(&args[1], path_cond)?;
                        let hi = self.translate_expr(&args[2], path_cond)?;
                        return Some(format!(
                            "(ite (< {} {}) {} (ite (> {} {}) {} {}))",
                            x, lo, lo, x, hi, hi, x
                        ));
                    }
                    "len" if args.len() == 1 => {
                        let sym = self.fresh_const("len", "Real");
                        self.assumptions.push(format!("(assert (>= {} 0.0))", sym));
                        return Some(sym);
                    }
                    _ => {}
                }

                // User-defined callee: translate args, emit call-site `req` VC, and
                // assume callee `ens` summary on a fresh result symbol.
                let mut smt_args = Vec::with_capacity(args.len());
                for a in args {
                    smt_args.push(self.translate_expr(a, path_cond)?);
                }

                if let Some(sig) = self.fn_sigs.get(function) {
                    let mut callee_env = HashMap::new();
                    for (param, arg_smt) in sig.params.iter().zip(smt_args.iter()) {
                        callee_env.insert(param.name.clone(), arg_smt.clone());
                    }

                    // Emit call-site `req` VC if callee has a precondition.
                    if let Some(req) = sig.precondition
                        && let Some(req_smt) = self.translate_expr_with_env(req, &callee_env)
                    {
                        let goal = match path_cond {
                            Some(pc) if pc != "true" => format!("(=> {} {})", pc, req_smt),
                            _ => req_smt,
                        };
                        let vc = self.render_vc(
                            "req",
                            Some(function.clone()),
                            format_contract_expr(req),
                            &goal,
                        );
                        self.call_vcs.push(vc);
                    }

                    let res_sym = self.fresh_const("call", "Real");
                    if let Some(ens) = sig.postcondition {
                        callee_env.insert("ret".to_string(), res_sym.clone());
                        callee_env.insert("result".to_string(), res_sym.clone());
                        if let Some(ens_smt) = self.translate_expr_with_env(ens, &callee_env) {
                            let assumption = match path_cond {
                                Some(pc) if pc != "true" => {
                                    format!("(assert (=> {} {}))", pc, ens_smt)
                                }
                                _ => format!("(assert {})", ens_smt),
                            };
                            self.assumptions.push(assumption);
                        }
                    }
                    return Some(res_sym);
                }

                None
            }

            _ => None,
        }
    }

    /// Translate a contract expression using an explicit variable mapping (no side effects).
    fn translate_expr_with_env(
        &mut self,
        expr: &Expr,
        custom_env: &HashMap<String, String>,
    ) -> Option<String> {
        let saved = std::mem::replace(&mut self.env, custom_env.clone());
        let res = self.translate_expr(expr, None);
        self.env = saved;
        res
    }

    /// Walk a statement list under `path_cond`, returning `(return_paths, fallthrough_expr)`.
    /// Each return path is `(path_condition_smt, return_value_smt)`.
    fn walk_stmts(
        &mut self,
        stmts: &[Spanned<Stmt>],
        mut path_cond: String,
    ) -> (Vec<(String, String)>, Option<String>) {
        let mut returns = Vec::new();
        let mut last_val: Option<String> = None;

        for (i, spanned) in stmts.iter().enumerate() {
            let is_last = i + 1 == stmts.len();
            match &spanned.node {
                Stmt::Let { name, value } => {
                    if let Some(val_smt) = self.translate_expr(value, Some(&path_cond)) {
                        let sym = self.fresh_const(&smt_ident(name), "Real");
                        self.assumptions
                            .push(format!("(assert (= {} {}))", sym, val_smt));
                        self.env.insert(name.clone(), sym);
                    } else {
                        // Invalidate previous binding if reassigned to untranslatable expr
                        self.env.remove(name);
                    }
                    last_val = None;
                }

                Stmt::Return(expr) => {
                    if let Some(val_smt) = self.translate_expr(expr, Some(&path_cond)) {
                        returns.push((path_cond.clone(), val_smt));
                    }
                    return (returns, None);
                }

                Stmt::Guard {
                    condition,
                    negated,
                    body,
                    else_body,
                    braceless,
                } => {
                    let Some(raw_cond) = self.translate_expr(condition, Some(&path_cond)) else {
                        last_val = None;
                        continue;
                    };
                    let cond_smt = if *negated {
                        format!("(not {})", raw_cond)
                    } else {
                        raw_cond
                    };
                    let then_pc = combine_and(Some(&path_cond), &cond_smt);
                    let else_pc = combine_and(Some(&path_cond), &format!("(not {})", cond_smt));

                    if *braceless {
                        // Early-return guard: `cond expr`
                        let saved_env = self.env.clone();
                        let (mut then_rets, then_val) = self.walk_stmts(body, then_pc.clone());
                        returns.append(&mut then_rets);
                        if let Some(tv) = then_val {
                            returns.push((then_pc, tv));
                        }
                        self.env = saved_env;
                        // Fallthrough is guarded by `(not cond_smt)`
                        path_cond = else_pc;
                        last_val = None;
                    } else if let Some(eb) = else_body {
                        let saved_env = self.env.clone();
                        let (mut then_rets, then_val) = self.walk_stmts(body, then_pc);
                        let then_env = std::mem::replace(&mut self.env, saved_env.clone());
                        let (mut else_rets, else_val) = self.walk_stmts(eb, else_pc);
                        let else_env = self.env.clone();

                        returns.append(&mut then_rets);
                        returns.append(&mut else_rets);

                        // Merge any variables bound in both branches
                        let mut merged_env = saved_env;
                        for (k, tv) in &then_env {
                            if let Some(ev) = else_env.get(k) {
                                if tv == ev {
                                    merged_env.insert(k.clone(), tv.clone());
                                } else {
                                    merged_env.insert(
                                        k.clone(),
                                        format!("(ite {} {} {})", cond_smt, tv, ev),
                                    );
                                }
                            }
                        }
                        self.env = merged_env;

                        last_val = match (then_val, else_val) {
                            (Some(tv), Some(ev)) => {
                                Some(format!("(ite {} {} {})", cond_smt, tv, ev))
                            }
                            _ => None,
                        };
                    } else {
                        // Single-branch braced guard without else
                        let saved_env = self.env.clone();
                        let (mut then_rets, _then_val) = self.walk_stmts(body, then_pc);
                        let then_has_early_return = !then_rets.is_empty();
                        returns.append(&mut then_rets);
                        let then_env = std::mem::replace(&mut self.env, saved_env.clone());
                        if then_has_early_return {
                            path_cond = else_pc;
                        } else {
                            // Merge variables reassigned in the then-branch
                            for (k, tv) in &then_env {
                                if let Some(ov) = saved_env.get(k)
                                    && tv != ov
                                {
                                    self.env.insert(
                                        k.clone(),
                                        format!("(ite {} {} {})", cond_smt, tv, ov),
                                    );
                                }
                            }
                        }
                        last_val = None;
                    }
                }

                Stmt::Expr(expr) => {
                    let val = self.translate_expr(expr, Some(&path_cond));
                    if is_last {
                        last_val = val;
                    } else {
                        last_val = None;
                    }
                }

                _ => {
                    last_val = None;
                }
            }
        }

        if let Some(val) = last_val.clone() {
            returns.push((path_cond, val));
        }

        (returns, last_val)
    }
}

fn combine_and(a: Option<&str>, b: &str) -> String {
    match a {
        None | Some("true") => b.to_string(),
        Some(prev) => format!("(and {} {})", prev, b),
    }
}

/// Generate all translatable SMT-LIB2 verification conditions for a program.
pub fn generate_program_vcs(program: &Program) -> Vec<VerificationCondition> {
    let mut fn_sigs: HashMap<String, FnSigInfo<'_>> = HashMap::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            params,
            precondition,
            postcondition,
            ..
        } = decl
        {
            fn_sigs.insert(
                name.clone(),
                FnSigInfo {
                    params,
                    precondition: precondition.as_ref(),
                    postcondition: postcondition.as_ref(),
                },
            );
        }
    }

    let mut vcs = Vec::new();

    for decl in &program.declarations {
        if let Decl::Function {
            name,
            params,
            precondition,
            postcondition,
            body,
            ..
        } = decl
        {
            let mut builder = FnSmtBuilder::new(name, params, precondition.as_ref(), &fn_sigs);
            let (return_paths, _) = builder.walk_stmts(body, "true".to_string());

            // Collect call-site `req` VCs recorded while walking the body.
            vcs.append(&mut builder.call_vcs);

            // Generate `ens` VC if the function has a postcondition and at least
            // one translatable return path.
            if let Some(ens) = postcondition
                && !return_paths.is_empty()
            {
                let mut path_goals = Vec::new();
                let mut all_ok = true;
                for (pc, ret_smt) in &return_paths {
                    let mut ens_env = builder.env.clone();
                    ens_env.insert("ret".to_string(), ret_smt.clone());
                    ens_env.insert("result".to_string(), ret_smt.clone());
                    if let Some(ens_smt) = builder.translate_expr_with_env(ens, &ens_env) {
                        let g = if pc == "true" {
                            ens_smt
                        } else {
                            format!("(=> {} {})", pc, ens_smt)
                        };
                        path_goals.push(g);
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok && !path_goals.is_empty() {
                    let combined_goal = if path_goals.len() == 1 {
                        path_goals.remove(0)
                    } else {
                        format!("(and {})", path_goals.join(" "))
                    };
                    vcs.push(builder.render_vc(
                        "ens",
                        None,
                        format_contract_expr(ens),
                        &combined_goal,
                    ));
                }
            }
        }
    }

    vcs
}

/// Maximum number of sequential Z3 solver invocations per `prove_program` call.
const MAX_Z3_OBLIGATIONS: usize = 32;

/// Hard wall-clock cap for all Z3 calls combined in a single `prove_program` invocation.
const MAX_TOTAL_Z3_MS: u64 = 15_000;

/// Invoke `z3` on a single SMT-LIB2 script with a hard parent-enforced timeout in milliseconds.
pub fn run_z3(smt2: &str, param_map: &[(String, String)], timeout_ms: u64) -> SmtOutcome {
    let clamped_ms = timeout_ms.clamp(100, 30_000);
    let timeout_secs = clamped_ms.div_ceil(1000).max(1);
    let mut child = match Command::new("z3")
        .args(["-in", &format!("-T:{timeout_secs}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return SmtOutcome::Unknown(format!("failed to spawn z3: {e}")),
    };

    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(smt2.as_bytes())
    {
        let _ = child.kill();
        let _ = child.wait();
        return SmtOutcome::Unknown(format!("failed to write to z3 stdin: {e}"));
    }

    // Drain stdout on a helper thread so a large model cannot deadlock the child pipe.
    let stdout_pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout_pipe {
            let _ = out.take(1_048_576).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_millis(clamped_ms);
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return SmtOutcome::Unknown(format!("failed to wait on z3: {e}"));
            }
        }
    };

    let raw_stdout = reader.join().unwrap_or_default();
    if timed_out {
        return SmtOutcome::Unknown(format!("z3 timed out after {clamped_ms}ms"));
    }

    let stdout = String::from_utf8_lossy(&raw_stdout);
    let first_line = stdout.lines().next().unwrap_or("").trim();

    match first_line {
        "unsat" => SmtOutcome::Proved,
        "sat" => {
            let model = parse_z3_model(&stdout, param_map);
            SmtOutcome::Counterexample(model)
        }
        "unknown" => SmtOutcome::Unknown("z3 returned unknown".to_string()),
        other => SmtOutcome::Unknown(format!("unexpected z3 output: {other}")),
    }
}

/// Parse concrete parameter assignments from Z3's `(get-model)` output.
fn parse_z3_model(stdout: &str, param_map: &[(String, String)]) -> BTreeMap<String, String> {
    let smt_to_ilo: HashMap<&str, &str> = param_map
        .iter()
        .map(|(s, o)| (s.as_str(), o.as_str()))
        .collect();

    let mut result = BTreeMap::new();
    let lines: Vec<&str> = stdout.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(rest) = trimmed.strip_prefix("(define-fun ") {
            let mut parts = rest.split_whitespace();
            if let Some(sym) = parts.next()
                && let Some(&orig_name) = smt_to_ilo.get(sym)
            {
                // Value is either on this line or the next line.
                // Strip only the single closing `)` of `(define-fun ...)`.
                let val_line = if i + 1 < lines.len() && !trimmed.ends_with(')') {
                    let next = lines[i + 1].trim();
                    next.strip_suffix(')').unwrap_or(next).trim()
                } else {
                    // Single-line `(define-fun v_x () Real 0.0)`
                    rest.strip_suffix(')')
                        .and_then(|s| s.rsplit_once("()"))
                        .and_then(|(_, after_args)| {
                            after_args.trim().split_once(char::is_whitespace)
                        })
                        .map(|(_, val)| val.trim())
                        .unwrap_or("")
                };
                if !val_line.is_empty() {
                    result.insert(orig_name.to_string(), normalize_smt_value(val_line));
                }
            }
        }
        i += 1;
    }
    result
}

/// Simplify common SMT-LIB2 numeric literals like `(- 5.0)` → `-5` and `(/ 1.0 2.0)` → `0.5`.
fn normalize_smt_value(raw: &str) -> String {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix("(- ").and_then(|r| r.strip_suffix(')')) {
        let norm = normalize_smt_value(inner);
        return format!("-{norm}");
    }
    if let Some(inner) = s.strip_prefix("(/ ").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() == 2
            && let (Ok(a), Ok(b)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>())
            && b != 0.0
        {
            return format!("{}", a / b);
        }
    }
    if let Ok(n) = s.parse::<f64>()
        && n.fract() == 0.0
    {
        return format!("{}", n as i64);
    }
    s.to_string()
}

/// Run the hybrid interval + SMT prover over a program's contract obligations.
pub fn prove_program(
    program: &Program,
    interval_obligations: &[ContractObligation],
    solver_mode: SolverMode,
    timeout_ms: u64,
    include_smt2: bool,
) -> Result<ProveReport, String> {
    let use_z3 = match solver_mode {
        SolverMode::None => false,
        SolverMode::Auto => z3_available(),
        SolverMode::Z3 => {
            if !z3_available() {
                return Err("requested --solver z3, but `z3` was not found on PATH".to_string());
            }
            true
        }
    };

    let vcs = generate_program_vcs(program);
    let mut used_vc = vec![false; vcs.len()];

    let mut obligations = Vec::with_capacity(interval_obligations.len());
    let mut proved_interval = 0usize;
    let mut proved_smt = 0usize;
    let mut counterexamples = 0usize;
    let mut unproved = 0usize;
    let mut z3_calls = 0usize;
    let total_deadline = Instant::now() + Duration::from_millis(MAX_TOTAL_Z3_MS);

    for ob in interval_obligations {
        // Match obligation to a generated SMT-LIB2 VC.
        let matched_idx = vcs.iter().enumerate().position(|(idx, vc)| {
            !used_vc[idx]
                && vc.function == ob.function
                && vc.kind == ob.kind
                && vc.target == ob.target
                && vc.expr == ob.expr
        });

        let vc_opt = matched_idx.map(|idx| {
            used_vc[idx] = true;
            &vcs[idx]
        });

        if ob.status == "proved" {
            proved_interval += 1;
            obligations.push(ProofObligation {
                function: ob.function.clone(),
                kind: ob.kind.clone(),
                target: ob.target.clone(),
                expr: ob.expr.clone(),
                status: "proved".to_string(),
                reason: ob.reason.clone(),
                line: ob.line,
                smt2: if include_smt2 {
                    vc_opt.map(|v| v.smt2.clone())
                } else {
                    None
                },
                counterexample: None,
            });
            continue;
        }

        // Unproved by interval abstract interpreter: attempt Z3 discharge if enabled
        // and within per-call obligation and total wall-clock budgets.
        if use_z3 && let Some(vc) = vc_opt {
            let remaining_ms = total_deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            let outcome = if z3_calls >= MAX_Z3_OBLIGATIONS {
                SmtOutcome::Unknown(format!(
                    "skipped: exceeded max {MAX_Z3_OBLIGATIONS} SMT obligations per call"
                ))
            } else if remaining_ms < 100 {
                SmtOutcome::Unknown(format!(
                    "skipped: exceeded total {MAX_TOTAL_Z3_MS}ms SMT budget"
                ))
            } else {
                z3_calls += 1;
                run_z3(&vc.smt2, &vc.param_map, timeout_ms.min(remaining_ms))
            };
            match outcome {
                SmtOutcome::Proved => {
                    proved_smt += 1;
                    obligations.push(ProofObligation {
                        function: ob.function.clone(),
                        kind: ob.kind.clone(),
                        target: ob.target.clone(),
                        expr: ob.expr.clone(),
                        status: "proved-smt".to_string(),
                        reason: "discharged by Z3 SMT solver".to_string(),
                        line: ob.line,
                        smt2: if include_smt2 {
                            Some(vc.smt2.clone())
                        } else {
                            None
                        },
                        counterexample: None,
                    });
                    continue;
                }
                SmtOutcome::Counterexample(model) => {
                    counterexamples += 1;
                    unproved += 1;
                    obligations.push(ProofObligation {
                        function: ob.function.clone(),
                        kind: ob.kind.clone(),
                        target: ob.target.clone(),
                        expr: ob.expr.clone(),
                        status: "counterexample".to_string(),
                        reason: "counterexample found by Z3 SMT solver".to_string(),
                        line: ob.line,
                        smt2: if include_smt2 {
                            Some(vc.smt2.clone())
                        } else {
                            None
                        },
                        counterexample: Some(model),
                    });
                    continue;
                }
                SmtOutcome::Unknown(msg) => {
                    unproved += 1;
                    obligations.push(ProofObligation {
                        function: ob.function.clone(),
                        kind: ob.kind.clone(),
                        target: ob.target.clone(),
                        expr: ob.expr.clone(),
                        status: "runtime-checked".to_string(),
                        reason: format!("{} (SMT: {})", ob.reason, msg),
                        line: ob.line,
                        smt2: if include_smt2 {
                            Some(vc.smt2.clone())
                        } else {
                            None
                        },
                        counterexample: None,
                    });
                    continue;
                }
            }
        }

        unproved += 1;
        obligations.push(ProofObligation {
            function: ob.function.clone(),
            kind: ob.kind.clone(),
            target: ob.target.clone(),
            expr: ob.expr.clone(),
            status: ob.status.clone(),
            reason: ob.reason.clone(),
            line: ob.line,
            smt2: if include_smt2 {
                vc_opt.map(|v| v.smt2.clone())
            } else {
                None
            },
            counterexample: None,
        });
    }

    let proved = proved_interval + proved_smt;
    let solver_label = if use_z3 { "z3" } else { "interval-only" };

    Ok(ProveReport {
        ok: unproved == 0 && counterexamples == 0,
        solver: solver_label.to_string(),
        proved,
        proved_interval,
        proved_smt,
        counterexamples,
        unproved,
        obligations,
    })
}

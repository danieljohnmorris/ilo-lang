//! Tier 3 opt-in SMT-LIB2 verification-condition generator and Z3 hybrid prover.
//!
//! Soundness model:
//! - `Type::Number` (`n`, IEEE-754 `f64`) is translated to SMT-LIB2 `Float64` (`QF_FP`)
//!   so floating-point rounding/NaN/infinity are modeled faithfully.
//! - `Type::I64`, `Type::U64`, `Type::U32` are translated to exact `Int` (`QF_LIA`/`QF_NIA`)
//!   with exact range constraints (no silent f64 rounding).
//! - `Type::Bool` is translated to `Bool`.
//! - Functions containing unsupported control flow (loops, `match`, destructuring,
//!   reassignment inside unmodeled blocks) fail closed to `"runtime-checked"` rather
//!   than proving against stale variable bindings.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ast::{BinOp, Decl, Expr, Literal, Param, Program, Spanned, Stmt, Type, UnaryOp};
use crate::interval::{ContractObligation, format_contract_expr};

/// Maximum number of sequential Z3 solver invocations per `prove_program` call.
const MAX_Z3_OBLIGATIONS: usize = 32;

/// Hard wall-clock cap for all Z3 calls combined in a single `prove_program` invocation.
const MAX_TOTAL_Z3_MS: u64 = 15_000;

/// Maximum recursive depth when inlining callee contract summaries.
const MAX_CONTRACT_CALL_DEPTH: usize = 4;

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

/// SMT-LIB2 sort tracked for every translated expression and binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmtSort {
    Float64,
    Int,
    Bool,
}

impl SmtSort {
    fn as_smt(self) -> &'static str {
        match self {
            SmtSort::Float64 => "Float64",
            SmtSort::Int => "Int",
            SmtSort::Bool => "Bool",
        }
    }
}

#[derive(Debug, Clone)]
struct SmtVal {
    expr: String,
    sort: SmtSort,
}

/// Enriched obligation record returned by `ilo prove` and `ilo_prove` MCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofObligation {
    pub function: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub expr: String,
    /// One of: `"proved"`, `"proved-smt"`, `"counterexample"`, `"vacuous"`, `"runtime-checked"`.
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
    pub vacuous: usize,
    pub unproved: usize,
    pub evidence_facts: Vec<String>,
    pub assumption_ledger: Vec<String>,
    pub obligations: Vec<ProofObligation>,
}

/// Outcome of running an external SMT solver on a single VC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmtOutcome {
    Proved,
    Counterexample(BTreeMap<String, String>),
    Unknown(String),
}

/// A generated SMT-LIB2 verification condition for a single obligation site.
#[derive(Debug, Clone)]
pub struct VerificationCondition {
    pub function: String,
    pub kind: String,
    pub target: Option<String>,
    pub expr: String,
    pub line: usize,
    /// Complete standalone SMT-LIB2 script (without trailing `(exit)` so multiple VCs
    /// can be concatenated with `(reset)` and a single final `(exit)`).
    pub smt2_body: String,
    pub param_map: Vec<(String, String)>, // (smt_name, original_ilo_name)
}

impl VerificationCondition {
    /// Full standalone SMT-LIB2 script suitable for piping a single VC to `z3 -in`.
    pub fn standalone_script(&self) -> String {
        format!("{}\n(exit)", self.smt2_body)
    }
}

#[derive(Clone)]
struct FnSigInfo<'a> {
    params: &'a [Param],
    return_type: &'a Type,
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

fn line_for_offset(source: Option<&str>, byte_offset: usize) -> usize {
    let Some(src) = source else {
        return 1;
    };
    let bytes = src.as_bytes();
    let clamped = byte_offset.min(bytes.len());
    bytes[..clamped].iter().filter(|&&b| b == b'\n').count() + 1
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

fn smt_sort_for_type(ty: &Type) -> Option<SmtSort> {
    match ty {
        Type::Number => Some(SmtSort::Float64),
        Type::U32 | Type::U64 | Type::I64 => Some(SmtSort::Int),
        Type::Bool => Some(SmtSort::Bool),
        _ => None,
    }
}

fn format_fp64(n: f64) -> Option<String> {
    if !n.is_finite() {
        return None;
    }
    let bits = n.to_bits();
    let sign = (bits >> 63) & 1;
    let exp = (bits >> 52) & 0x7ff;
    let sig = bits & 0x000f_ffff_ffff_ffff;
    Some(format!("(fp #b{sign} #b{exp:011b} #x{sig:013x})"))
}

fn format_int_lit(n: f64) -> Option<String> {
    if !n.is_finite() || n.fract() != 0.0 || n.abs() > 9_007_199_254_740_992.0 {
        return None;
    }
    let i = n as i64;
    if i < 0 {
        Some(format!("(- {})", i.unsigned_abs()))
    } else {
        Some(i.to_string())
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

/// Result of walking a statement block in the symbolic translator.
struct WalkOutcome {
    /// Early-return sites `(line, path_cond, return_value)`.
    early_returns: Vec<(usize, String, SmtVal)>,
    /// Fallthrough tail value `(line, narrowed_path_cond, val)` if the block did not definitely return.
    fallthrough_val: Option<(usize, String, SmtVal)>,
    /// True only if every control-flow path through this block executes `Stmt::Return`
    /// or a braceless early-return guard that unconditionally returns.
    definitely_returns: bool,
}

/// Symbolic translation context for a single function.
struct FnSmtBuilder<'a> {
    fn_name: String,
    source: Option<&'a str>,
    fn_sigs: &'a HashMap<String, FnSigInfo<'a>>,
    declarations: Vec<String>,
    assumptions: Vec<String>,
    param_map: Vec<(String, String)>,
    env: HashMap<String, SmtVal>,
    fresh_counter: usize,
    uses_fp: bool,
    uses_int: bool,
    uses_nonlinear_int: bool,
    /// Set to true if the function contains any unsupported statement (loops, match,
    /// destructuring, etc.) so we fail closed instead of proving against stale state.
    unsound: bool,
    /// Active contract functions on the translation call stack (prevents infinite recursion).
    active_contracts: HashSet<String>,
    contract_depth: usize,
    call_vcs: Vec<VerificationCondition>,
}

impl<'a> FnSmtBuilder<'a> {
    fn new(
        fn_name: &str,
        params: &[Param],
        precondition: Option<&Expr>,
        source: Option<&'a str>,
        fn_sigs: &'a HashMap<String, FnSigInfo<'a>>,
    ) -> Self {
        let mut builder = Self {
            fn_name: fn_name.to_string(),
            source,
            fn_sigs,
            declarations: Vec::new(),
            assumptions: Vec::new(),
            param_map: Vec::new(),
            env: HashMap::new(),
            fresh_counter: 0,
            uses_fp: false,
            uses_int: false,
            uses_nonlinear_int: false,
            unsound: false,
            active_contracts: HashSet::new(),
            contract_depth: 0,
            call_vcs: Vec::new(),
        };

        for p in params {
            if let Some(sort) = smt_sort_for_type(&p.ty) {
                let sym = smt_ident(&p.name);
                match sort {
                    SmtSort::Float64 => builder.uses_fp = true,
                    SmtSort::Int => builder.uses_int = true,
                    SmtSort::Bool => {}
                }
                builder
                    .declarations
                    .push(format!("(declare-const {} {})", sym, sort.as_smt()));
                // Constrain integer subtypes to their declared domain.
                match p.ty {
                    Type::U32 => {
                        builder
                            .assumptions
                            .push(format!("(assert (and (>= {sym} 0) (<= {sym} 4294967295)))"));
                    }
                    Type::U64 => {
                        builder.assumptions.push(format!("(assert (>= {sym} 0))"));
                    }
                    _ => {}
                }
                builder.param_map.push((sym.clone(), p.name.clone()));
                builder
                    .env
                    .insert(p.name.clone(), SmtVal { expr: sym, sort });
            }
        }

        if let Some(req) = precondition {
            builder.active_contracts.insert(fn_name.to_string());
            if let Some(req_val) = builder.translate_expr(req, None, 1, None)
                && req_val.sort == SmtSort::Bool
            {
                builder
                    .assumptions
                    .push(format!("(assert {})", req_val.expr));
            }
            builder.active_contracts.remove(fn_name);
        }

        builder
    }

    fn fresh_const(&mut self, prefix: &str, sort: SmtSort) -> SmtVal {
        self.fresh_counter += 1;
        let name = format!("__{}_{}", prefix, self.fresh_counter);
        match sort {
            SmtSort::Float64 => self.uses_fp = true,
            SmtSort::Int => self.uses_int = true,
            SmtSort::Bool => {}
        }
        self.declarations
            .push(format!("(declare-const {} {})", name, sort.as_smt()));
        SmtVal { expr: name, sort }
    }

    fn select_logic(&self) -> &'static str {
        match (self.uses_fp, self.uses_int, self.uses_nonlinear_int) {
            (true, false, _) => "QF_FP",
            (false, true, false) => "QF_LIA",
            (false, true, true) => "QF_NIA",
            (false, false, _) => "QF_LIA",
            (true, true, _) => "ALL",
        }
    }

    fn render_vc(
        &self,
        kind: &str,
        target: Option<String>,
        expr_text: String,
        line: usize,
        goal_smt: &str,
    ) -> VerificationCondition {
        let logic = self.select_logic();
        let mut lines = Vec::new();
        lines.push(format!(
            "; ilo prove VC: fn={} kind={} line={} expr={}",
            self.fn_name, kind, line, expr_text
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

        VerificationCondition {
            function: self.fn_name.clone(),
            kind: kind.to_string(),
            target,
            expr: expr_text,
            line,
            smt2_body: lines.join("\n"),
            param_map: self.param_map.clone(),
        }
    }

    fn coerce_literal_for_sort(&mut self, expr: &Expr, target_sort: SmtSort) -> Option<SmtVal> {
        if let Expr::Literal(Literal::Number(n)) = expr {
            return match target_sort {
                SmtSort::Float64 => {
                    self.uses_fp = true;
                    Some(SmtVal {
                        expr: format_fp64(*n)?,
                        sort: SmtSort::Float64,
                    })
                }
                SmtSort::Int => {
                    self.uses_int = true;
                    Some(SmtVal {
                        expr: format_int_lit(*n)?,
                        sort: SmtSort::Int,
                    })
                }
                SmtSort::Bool => None,
            };
        }
        if let Expr::UnaryOp {
            op: UnaryOp::Negate,
            operand,
        } = expr
            && let Expr::Literal(Literal::Number(n)) = operand.as_ref()
        {
            return self.coerce_literal_for_sort(&Expr::Literal(Literal::Number(-*n)), target_sort);
        }
        None
    }

    /// Translate an expression in the current symbolic environment.
    /// `expected_num_sort` hints whether a bare numeric literal should be `Int` or `Float64`.
    fn translate_expr(
        &mut self,
        expr: &Expr,
        path_cond: Option<&str>,
        line: usize,
        expected_num_sort: Option<SmtSort>,
    ) -> Option<SmtVal> {
        match expr {
            Expr::Literal(Literal::Number(n)) => {
                let sort = expected_num_sort.unwrap_or(SmtSort::Float64);
                match sort {
                    SmtSort::Float64 => {
                        self.uses_fp = true;
                        Some(SmtVal {
                            expr: format_fp64(*n)?,
                            sort: SmtSort::Float64,
                        })
                    }
                    SmtSort::Int => {
                        self.uses_int = true;
                        Some(SmtVal {
                            expr: format_int_lit(*n)?,
                            sort: SmtSort::Int,
                        })
                    }
                    SmtSort::Bool => None,
                }
            }
            Expr::Literal(Literal::Bool(b)) => Some(SmtVal {
                expr: if *b { "true" } else { "false" }.to_string(),
                sort: SmtSort::Bool,
            }),
            Expr::Literal(Literal::Text(_)) | Expr::Literal(Literal::Nil) => None,

            Expr::Ref(name) => self.env.get(name).cloned(),

            Expr::UnaryOp { op, operand } => match op {
                UnaryOp::Not => {
                    let inner = self.translate_expr(operand, path_cond, line, None)?;
                    if inner.sort != SmtSort::Bool {
                        return None;
                    }
                    Some(SmtVal {
                        expr: format!("(not {})", inner.expr),
                        sort: SmtSort::Bool,
                    })
                }
                UnaryOp::Negate => {
                    let inner = self.translate_expr(operand, path_cond, line, expected_num_sort)?;
                    match inner.sort {
                        SmtSort::Float64 => Some(SmtVal {
                            expr: format!("(fp.neg {})", inner.expr),
                            sort: SmtSort::Float64,
                        }),
                        SmtSort::Int => Some(SmtVal {
                            expr: format!("(- {})", inner.expr),
                            sort: SmtSort::Int,
                        }),
                        SmtSort::Bool => None,
                    }
                }
            },

            Expr::BinOp { op, left, right } => {
                match op {
                    BinOp::And | BinOp::Or => {
                        let l = self.translate_expr(left, path_cond, line, None)?;
                        let r = self.translate_expr(right, path_cond, line, None)?;
                        if l.sort != SmtSort::Bool || r.sort != SmtSort::Bool {
                            return None;
                        }
                        let sym = if matches!(op, BinOp::And) {
                            "and"
                        } else {
                            "or"
                        };
                        return Some(SmtVal {
                            expr: format!("({sym} {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        });
                    }
                    BinOp::Append => return None,
                    _ => {}
                }

                // Resolve operand sorts, coercing bare numeric literals to match the non-literal side.
                let (l, r) = if is_numeric_literal(left) && !is_numeric_literal(right) {
                    let rv = self.translate_expr(right, path_cond, line, expected_num_sort)?;
                    let lv = self
                        .coerce_literal_for_sort(left, rv.sort)
                        .or_else(|| self.translate_expr(left, path_cond, line, Some(rv.sort)))?;
                    (lv, rv)
                } else if !is_numeric_literal(left) && is_numeric_literal(right) {
                    let lv = self.translate_expr(left, path_cond, line, expected_num_sort)?;
                    let rv = self
                        .coerce_literal_for_sort(right, lv.sort)
                        .or_else(|| self.translate_expr(right, path_cond, line, Some(lv.sort)))?;
                    (lv, rv)
                } else {
                    let lv = self.translate_expr(left, path_cond, line, expected_num_sort)?;
                    let rv = self.translate_expr(right, path_cond, line, Some(lv.sort))?;
                    (lv, rv)
                };

                let (l, r) = match (l.sort, r.sort) {
                    (a, b) if a == b => (l, r),
                    (SmtSort::Int, SmtSort::Float64) => {
                        self.uses_fp = true;
                        (
                            SmtVal {
                                expr: format!("((_ to_fp 11 53) RNE {})", l.expr),
                                sort: SmtSort::Float64,
                            },
                            r,
                        )
                    }
                    (SmtSort::Float64, SmtSort::Int) => {
                        self.uses_fp = true;
                        (
                            l,
                            SmtVal {
                                expr: format!("((_ to_fp 11 53) RNE {})", r.expr),
                                sort: SmtSort::Float64,
                            },
                        )
                    }
                    _ => return None,
                };

                match l.sort {
                    SmtSort::Bool => match op {
                        BinOp::Equals => Some(SmtVal {
                            expr: format!("(= {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::NotEquals => Some(SmtVal {
                            expr: format!("(not (= {} {}))", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        _ => None,
                    },
                    SmtSort::Int => match op {
                        BinOp::Add => Some(SmtVal {
                            expr: format!("(+ {} {})", l.expr, r.expr),
                            sort: SmtSort::Int,
                        }),
                        BinOp::Subtract => Some(SmtVal {
                            expr: format!("(- {} {})", l.expr, r.expr),
                            sort: SmtSort::Int,
                        }),
                        BinOp::Multiply => {
                            if !is_numeric_literal(left) && !is_numeric_literal(right) {
                                self.uses_nonlinear_int = true;
                            }
                            Some(SmtVal {
                                expr: format!("(* {} {})", l.expr, r.expr),
                                sort: SmtSort::Int,
                            })
                        }
                        BinOp::Divide => {
                            // `ilo` division is always IEEE-754 f64 division (e.g. `/ 7 2 == 3.5`).
                            self.uses_fp = true;
                            Some(SmtVal {
                                expr: format!(
                                    "(fp.div RNE ((_ to_fp 11 53) RNE {}) ((_ to_fp 11 53) RNE {}))",
                                    l.expr, r.expr
                                ),
                                sort: SmtSort::Float64,
                            })
                        }
                        BinOp::Equals => Some(SmtVal {
                            expr: format!("(= {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::NotEquals => Some(SmtVal {
                            expr: format!("(not (= {} {}))", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::GreaterThan => Some(SmtVal {
                            expr: format!("(> {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::LessThan => Some(SmtVal {
                            expr: format!("(< {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::GreaterOrEqual => Some(SmtVal {
                            expr: format!("(>= {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::LessOrEqual => Some(SmtVal {
                            expr: format!("(<= {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        _ => None,
                    },
                    SmtSort::Float64 => match op {
                        BinOp::Add => Some(SmtVal {
                            expr: format!("(fp.add RNE {} {})", l.expr, r.expr),
                            sort: SmtSort::Float64,
                        }),
                        BinOp::Subtract => Some(SmtVal {
                            expr: format!("(fp.sub RNE {} {})", l.expr, r.expr),
                            sort: SmtSort::Float64,
                        }),
                        BinOp::Multiply => Some(SmtVal {
                            expr: format!("(fp.mul RNE {} {})", l.expr, r.expr),
                            sort: SmtSort::Float64,
                        }),
                        BinOp::Divide => Some(SmtVal {
                            expr: format!("(fp.div RNE {} {})", l.expr, r.expr),
                            sort: SmtSort::Float64,
                        }),
                        BinOp::Equals => Some(SmtVal {
                            expr: format!("(fp.eq {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::NotEquals => Some(SmtVal {
                            expr: format!("(not (fp.eq {} {}))", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::GreaterThan => Some(SmtVal {
                            expr: format!("(fp.gt {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::LessThan => Some(SmtVal {
                            expr: format!("(fp.lt {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::GreaterOrEqual => Some(SmtVal {
                            expr: format!("(fp.geq {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        BinOp::LessOrEqual => Some(SmtVal {
                            expr: format!("(fp.leq {} {})", l.expr, r.expr),
                            sort: SmtSort::Bool,
                        }),
                        _ => None,
                    },
                }
            }

            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let c = self.translate_expr(condition, path_cond, line, None)?;
                if c.sort != SmtSort::Bool {
                    return None;
                }
                let then_pc = combine_and(path_cond, &c.expr);
                let else_pc = combine_and(path_cond, &format!("(not {})", c.expr));
                let t = self.translate_expr(then_expr, Some(&then_pc), line, expected_num_sort)?;
                let e = self.translate_expr(else_expr, Some(&else_pc), line, Some(t.sort))?;
                if t.sort != e.sort {
                    return None;
                }
                Some(SmtVal {
                    expr: format!("(ite {} {} {})", c.expr, t.expr, e.expr),
                    sort: t.sort,
                })
            }

            Expr::Call { function, args, .. } => {
                match function.as_str() {
                    "abs" if args.len() == 1 => {
                        let x =
                            self.translate_expr(&args[0], path_cond, line, expected_num_sort)?;
                        return match x.sort {
                            SmtSort::Float64 => Some(SmtVal {
                                expr: format!("(fp.abs {})", x.expr),
                                sort: SmtSort::Float64,
                            }),
                            SmtSort::Int => Some(SmtVal {
                                expr: format!("(ite (< {} 0) (- {}) {})", x.expr, x.expr, x.expr),
                                sort: SmtSort::Int,
                            }),
                            SmtSort::Bool => None,
                        };
                    }
                    "min" if args.len() == 2 => {
                        let a =
                            self.translate_expr(&args[0], path_cond, line, expected_num_sort)?;
                        let b = self.translate_expr(&args[1], path_cond, line, Some(a.sort))?;
                        if a.sort != b.sort {
                            return None;
                        }
                        return match a.sort {
                            SmtSort::Float64 => Some(SmtVal {
                                expr: format!("(fp.min {} {})", a.expr, b.expr),
                                sort: SmtSort::Float64,
                            }),
                            SmtSort::Int => Some(SmtVal {
                                expr: format!(
                                    "(ite (<= {} {}) {} {})",
                                    a.expr, b.expr, a.expr, b.expr
                                ),
                                sort: SmtSort::Int,
                            }),
                            SmtSort::Bool => None,
                        };
                    }
                    "max" if args.len() == 2 => {
                        let a =
                            self.translate_expr(&args[0], path_cond, line, expected_num_sort)?;
                        let b = self.translate_expr(&args[1], path_cond, line, Some(a.sort))?;
                        if a.sort != b.sort {
                            return None;
                        }
                        return match a.sort {
                            SmtSort::Float64 => Some(SmtVal {
                                expr: format!("(fp.max {} {})", a.expr, b.expr),
                                sort: SmtSort::Float64,
                            }),
                            SmtSort::Int => Some(SmtVal {
                                expr: format!(
                                    "(ite (>= {} {}) {} {})",
                                    a.expr, b.expr, a.expr, b.expr
                                ),
                                sort: SmtSort::Int,
                            }),
                            SmtSort::Bool => None,
                        };
                    }
                    "len" if args.len() == 1 => {
                        let sort = expected_num_sort.unwrap_or(SmtSort::Float64);
                        let sym = self.fresh_const("len", sort);
                        match sort {
                            SmtSort::Float64 => {
                                let zero = format_fp64(0.0)?;
                                self.assumptions
                                    .push(format!("(assert (fp.geq {} {}))", sym.expr, zero));
                            }
                            SmtSort::Int => {
                                self.assumptions
                                    .push(format!("(assert (>= {} 0))", sym.expr));
                            }
                            SmtSort::Bool => return None,
                        }
                        return Some(sym);
                    }
                    _ => {}
                }

                // Prevent infinite recursion when translating recursive contracts.
                if self.active_contracts.contains(function)
                    || self.contract_depth >= MAX_CONTRACT_CALL_DEPTH
                {
                    return None;
                }

                let sig = self.fn_sigs.get(function)?.clone();
                let mut smt_args = Vec::with_capacity(args.len());
                for (arg_expr, param) in args.iter().zip(sig.params.iter()) {
                    let hint = smt_sort_for_type(&param.ty);
                    smt_args.push(self.translate_expr(arg_expr, path_cond, line, hint)?);
                }

                let mut callee_env = HashMap::new();
                for (param, arg_val) in sig.params.iter().zip(smt_args.iter()) {
                    callee_env.insert(param.name.clone(), arg_val.clone());
                }

                // Emit call-site `req` VC if callee has a precondition and we are in body context.
                if let Some(pc_opt) = path_cond
                    && let Some(req) = sig.precondition
                {
                    self.active_contracts.insert(function.clone());
                    self.contract_depth += 1;
                    let req_res = self.translate_expr_with_env(req, &callee_env, line);
                    self.contract_depth -= 1;
                    self.active_contracts.remove(function);

                    if let Some(req_val) = req_res
                        && req_val.sort == SmtSort::Bool
                    {
                        let goal = if pc_opt != "true" {
                            format!("(=> {} {})", pc_opt, req_val.expr)
                        } else {
                            req_val.expr
                        };
                        let vc = self.render_vc(
                            "req",
                            Some(function.clone()),
                            format_contract_expr(req),
                            line,
                            &goal,
                        );
                        self.call_vcs.push(vc);
                    }
                }

                let ret_sort = smt_sort_for_type(sig.return_type)?;
                let res_sym = self.fresh_const("call", ret_sort);
                if let Some(ens) = sig.postcondition {
                    callee_env.insert("ret".to_string(), res_sym.clone());
                    callee_env.insert("result".to_string(), res_sym.clone());
                    self.active_contracts.insert(function.clone());
                    self.contract_depth += 1;
                    let ens_res = self.translate_expr_with_env(ens, &callee_env, line);
                    self.contract_depth -= 1;
                    self.active_contracts.remove(function);

                    if let Some(ens_val) = ens_res
                        && ens_val.sort == SmtSort::Bool
                    {
                        let assumption = match path_cond {
                            Some(pc) if pc != "true" => {
                                format!("(assert (=> {} {}))", pc, ens_val.expr)
                            }
                            _ => format!("(assert {})", ens_val.expr),
                        };
                        self.assumptions.push(assumption);
                    }
                }
                Some(res_sym)
            }

            _ => None,
        }
    }

    fn translate_expr_with_env(
        &mut self,
        expr: &Expr,
        custom_env: &HashMap<String, SmtVal>,
        line: usize,
    ) -> Option<SmtVal> {
        let saved = std::mem::replace(&mut self.env, custom_env.clone());
        let res = self.translate_expr(expr, None, line, None);
        self.env = saved;
        res
    }

    /// Walk a statement list under `path_cond`.
    /// Tracks `definitely_returns` separately from branch tail values so braced guards
    /// without `ret` do not erase fallthrough paths.
    fn walk_stmts(
        &mut self,
        stmts: &[Spanned<Stmt>],
        mut path_cond: String,
        ret_hint: Option<SmtSort>,
    ) -> WalkOutcome {
        let mut early_returns = Vec::new();
        let mut fallthrough_val: Option<(usize, String, SmtVal)> = None;

        for (i, spanned) in stmts.iter().enumerate() {
            let is_last = i + 1 == stmts.len();
            let stmt_line = line_for_offset(self.source, spanned.span.start);

            match &spanned.node {
                Stmt::Let { name, value } => {
                    if let Some(val) = self.translate_expr(value, Some(&path_cond), stmt_line, None)
                    {
                        let sym = self.fresh_const(&smt_ident(name), val.sort);
                        self.assumptions
                            .push(format!("(assert (= {} {}))", sym.expr, val.expr));
                        self.env.insert(name.clone(), sym);
                    } else {
                        self.env.remove(name);
                    }
                    fallthrough_val = None;
                }

                Stmt::Return(expr) => {
                    if let Some(val) =
                        self.translate_expr(expr, Some(&path_cond), stmt_line, ret_hint)
                    {
                        early_returns.push((stmt_line, path_cond, val));
                    } else {
                        self.unsound = true;
                    }
                    return WalkOutcome {
                        early_returns,
                        fallthrough_val: None,
                        definitely_returns: true,
                    };
                }

                Stmt::Guard {
                    condition,
                    negated,
                    body,
                    else_body,
                    braceless,
                } => {
                    let Some(raw_cond) =
                        self.translate_expr(condition, Some(&path_cond), stmt_line, None)
                    else {
                        self.unsound = true;
                        return WalkOutcome {
                            early_returns,
                            fallthrough_val: None,
                            definitely_returns: false,
                        };
                    };
                    if raw_cond.sort != SmtSort::Bool {
                        self.unsound = true;
                        return WalkOutcome {
                            early_returns,
                            fallthrough_val: None,
                            definitely_returns: false,
                        };
                    }
                    let cond_smt = if *negated {
                        format!("(not {})", raw_cond.expr)
                    } else {
                        raw_cond.expr
                    };
                    let then_pc = combine_and(Some(&path_cond), &cond_smt);
                    let else_pc = combine_and(Some(&path_cond), &format!("(not {})", cond_smt));

                    if *braceless {
                        // Braceless guard (`cond expr`) always early-returns on `cond`.
                        let saved_env = self.env.clone();
                        let mut then_out = self.walk_stmts(body, then_pc.clone(), ret_hint);
                        early_returns.append(&mut then_out.early_returns);
                        if let Some((ln, _, tv)) = then_out.fallthrough_val {
                            early_returns.push((ln, then_pc, tv));
                        }
                        self.env = saved_env;
                        path_cond = else_pc;
                        fallthrough_val = None;
                    } else if let Some(eb) = else_body {
                        let saved_env = self.env.clone();
                        let mut then_out = self.walk_stmts(body, then_pc, ret_hint);
                        let then_env = std::mem::replace(&mut self.env, saved_env.clone());
                        let mut else_out = self.walk_stmts(eb, else_pc, ret_hint);
                        let else_env = self.env.clone();

                        early_returns.append(&mut then_out.early_returns);
                        early_returns.append(&mut else_out.early_returns);

                        if then_out.definitely_returns && else_out.definitely_returns {
                            return WalkOutcome {
                                early_returns,
                                fallthrough_val: None,
                                definitely_returns: true,
                            };
                        }

                        // Merge variables bound in both branches when sorts match.
                        let mut merged_env = saved_env;
                        for (k, tv) in &then_env {
                            if let Some(ev) = else_env.get(k)
                                && tv.sort == ev.sort
                            {
                                if tv.expr == ev.expr {
                                    merged_env.insert(k.clone(), tv.clone());
                                } else {
                                    merged_env.insert(
                                        k.clone(),
                                        SmtVal {
                                            expr: format!(
                                                "(ite {} {} {})",
                                                cond_smt, tv.expr, ev.expr
                                            ),
                                            sort: tv.sort,
                                        },
                                    );
                                }
                            } else {
                                merged_env.remove(k);
                            }
                        }
                        self.env = merged_env;

                        fallthrough_val = match (then_out.fallthrough_val, else_out.fallthrough_val)
                        {
                            (Some((ln, _, tv)), Some((_, _, ev))) if tv.sort == ev.sort => Some((
                                ln,
                                path_cond.clone(),
                                SmtVal {
                                    expr: format!("(ite {} {} {})", cond_smt, tv.expr, ev.expr),
                                    sort: tv.sort,
                                },
                            )),
                            _ => None,
                        };
                    } else {
                        // Single-branch braced guard without `else`: only narrow `path_cond`
                        // if the `then` branch *definitely* executes `Stmt::Return`.
                        let saved_env = self.env.clone();
                        let mut then_out = self.walk_stmts(body, then_pc, ret_hint);
                        early_returns.append(&mut then_out.early_returns);
                        let then_env = std::mem::replace(&mut self.env, saved_env.clone());

                        if then_out.definitely_returns {
                            path_cond = else_pc;
                        } else {
                            // Merge variables mutated in the `then` branch; drop any incompatible ones.
                            for (k, tv) in &then_env {
                                if let Some(ov) = saved_env.get(k) {
                                    if tv.sort == ov.sort && tv.expr != ov.expr {
                                        self.env.insert(
                                            k.clone(),
                                            SmtVal {
                                                expr: format!(
                                                    "(ite {} {} {})",
                                                    cond_smt, tv.expr, ov.expr
                                                ),
                                                sort: tv.sort,
                                            },
                                        );
                                    } else if tv.sort != ov.sort {
                                        self.env.remove(k);
                                    }
                                }
                            }
                        }
                        fallthrough_val = None;
                    }
                }

                Stmt::Expr(expr) => {
                    let hint = if is_last { ret_hint } else { None };
                    let val = self.translate_expr(expr, Some(&path_cond), stmt_line, hint);
                    if is_last {
                        fallthrough_val = val.map(|v| (stmt_line, path_cond.clone(), v));
                    } else {
                        fallthrough_val = None;
                    }
                }

                // Unsupported control flow (While, ForEach, ForRange, Match, Destructure, etc.):
                // fail closed so we never prove against stale variable bindings.
                _ => {
                    self.unsound = true;
                    return WalkOutcome {
                        early_returns,
                        fallthrough_val: None,
                        definitely_returns: false,
                    };
                }
            }
        }

        WalkOutcome {
            early_returns,
            fallthrough_val,
            definitely_returns: false,
        }
    }
}

fn combine_and(a: Option<&str>, b: &str) -> String {
    match a {
        None | Some("true") => b.to_string(),
        Some(prev) => format!("(and {} {})", prev, b),
    }
}

/// Generate all sound, translatable SMT-LIB2 verification conditions for a program.
pub fn generate_program_vcs(program: &Program) -> Vec<VerificationCondition> {
    let mut fn_sigs: HashMap<String, FnSigInfo<'_>> = HashMap::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            params,
            return_type,
            precondition,
            postcondition,
            ..
        } = decl
        {
            fn_sigs.insert(
                name.clone(),
                FnSigInfo {
                    params,
                    return_type,
                    precondition: precondition.as_ref(),
                    postcondition: postcondition.as_ref(),
                },
            );
        }
    }

    let mut vcs = Vec::new();
    let source = program.source.as_deref();

    for decl in &program.declarations {
        if let Decl::Function {
            name,
            params,
            return_type,
            precondition,
            postcondition,
            body,
            ..
        } = decl
        {
            let ret_hint = smt_sort_for_type(return_type);
            let mut builder =
                FnSmtBuilder::new(name, params, precondition.as_ref(), source, &fn_sigs);
            let walk = builder.walk_stmts(body, "true".to_string(), ret_hint);

            // Fail closed if the function body hit unsupported control flow.
            if builder.unsound {
                continue;
            }

            // Collect call-site `req` VCs recorded while walking the body.
            vcs.append(&mut builder.call_vcs);

            // Emit one `ens` VC per return site so site matching is exact.
            if let Some(ens) = postcondition {
                let mut all_returns = walk.early_returns;
                if let Some((ln, pc, val)) = walk.fallthrough_val {
                    all_returns.push((ln, pc, val));
                }

                for (ret_line, pc, ret_val) in all_returns {
                    let mut ens_env = builder.env.clone();
                    ens_env.insert("ret".to_string(), ret_val.clone());
                    ens_env.insert("result".to_string(), ret_val);

                    builder.active_contracts.insert(name.clone());
                    let ens_res = builder.translate_expr_with_env(ens, &ens_env, ret_line);
                    builder.active_contracts.remove(name);

                    if let Some(ens_val) = ens_res
                        && ens_val.sort == SmtSort::Bool
                    {
                        let goal = if pc == "true" {
                            ens_val.expr
                        } else {
                            format!("(=> {} {})", pc, ens_val.expr)
                        };
                        vcs.push(builder.render_vc(
                            "ens",
                            None,
                            format_contract_expr(ens),
                            ret_line,
                            &goal,
                        ));
                    }
                }
            }
        }
    }

    vcs
}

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

fn parse_bitvec_token(tok: &str) -> Option<u64> {
    if let Some(bin) = tok.strip_prefix("#b") {
        u64::from_str_radix(bin, 2).ok()
    } else if let Some(hex) = tok.strip_prefix("#x") {
        u64::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

/// Simplify SMT-LIB2 model values without losing precision or saturating large integers.
fn normalize_smt_value(raw: &str) -> String {
    let s = raw.trim();

    // IEEE-754 Float64 special values
    match s {
        "(_ +zero 11 53)" => return "0".to_string(),
        "(_ -zero 11 53)" => return "-0".to_string(),
        "(_ +oo 11 53)" => return "inf".to_string(),
        "(_ -oo 11 53)" => return "-inf".to_string(),
        "(_ NaN 11 53)" => return "NaN".to_string(),
        _ => {}
    }

    // IEEE-754 Float64 bit-triple: `(fp #bS #bEXP #xSIG)`
    if let Some(inner) = s.strip_prefix("(fp ").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() == 3
            && let (Some(sign), Some(exp), Some(sig)) = (
                parse_bitvec_token(parts[0]),
                parse_bitvec_token(parts[1]),
                parse_bitvec_token(parts[2]),
            )
        {
            let bits = (sign << 63) | ((exp & 0x7ff) << 52) | (sig & 0x000f_ffff_ffff_ffff);
            let f = f64::from_bits(bits);
            return format!("{f}");
        }
    }

    // Unary minus: `(- X)`
    if let Some(inner) = s.strip_prefix("(- ").and_then(|r| r.strip_suffix(')')) {
        let norm = normalize_smt_value(inner);
        return format!("-{norm}");
    }

    // Rational: `(/ A B)`
    if let Some(inner) = s.strip_prefix("(/ ").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() == 2
            && let (Ok(a), Ok(b)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>())
            && b != 0.0
            && (a / b).is_finite()
        {
            return format!("{}", a / b);
        }
    }

    // Exact decimal with trailing `.0` — strip `.0` as string (never cast to i64!).
    if let Some(int_part) = s.strip_suffix(".0")
        && !int_part.is_empty()
        && int_part.chars().all(|c| c.is_ascii_digit())
    {
        return int_part.to_string();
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
    check_vacuous: bool,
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
        // Match obligation strictly by (function, kind, target, line, expr).
        let matched_idx = vcs
            .iter()
            .enumerate()
            .position(|(idx, vc)| {
                !used_vc[idx]
                    && vc.function == ob.function
                    && vc.kind == ob.kind
                    && vc.target == ob.target
                    && vc.line == ob.line
                    && vc.expr == ob.expr
            })
            .or_else(|| {
                // Fallback when line metadata wasn't attached on a single-site obligation.
                let mut matches = vcs.iter().enumerate().filter(|(idx, vc)| {
                    !used_vc[*idx]
                        && vc.function == ob.function
                        && vc.kind == ob.kind
                        && vc.target == ob.target
                        && vc.expr == ob.expr
                });
                let first = matches.next();
                if matches.next().is_none() {
                    first.map(|(idx, _)| idx)
                } else {
                    None
                }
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
                    vc_opt.map(|v| v.smt2_body.clone())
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
                run_z3(
                    &vc.standalone_script(),
                    &vc.param_map,
                    timeout_ms.min(remaining_ms),
                )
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
                            Some(vc.smt2_body.clone())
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
                            Some(vc.smt2_body.clone())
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
                            Some(vc.smt2_body.clone())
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
                vc_opt.map(|v| v.smt2_body.clone())
            } else {
                None
            },
            counterexample: None,
        });
    }

    let proved = proved_interval + proved_smt;
    let solver_label = if use_z3 { "z3" } else { "interval-only" };

    let mut vacuous = 0usize;
    let mut evidence_facts: Vec<String> = Vec::new();
    let mut assumption_ledger: Vec<String> = Vec::new();
    let mut has_fp = false;

    if use_z3 {
        // Optional `vc_non_vacuity` check: verify `sat(req)` for each function with a precondition.
        let mut fn_sigs: HashMap<String, FnSigInfo<'_>> = HashMap::new();
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                params,
                return_type,
                precondition,
                postcondition,
                ..
            } = decl
            {
                if params.iter().any(|p| matches!(p.ty, Type::Number)) {
                    has_fp = true;
                }
                fn_sigs.insert(
                    name.clone(),
                    FnSigInfo {
                        params,
                        return_type,
                        precondition: precondition.as_ref(),
                        postcondition: postcondition.as_ref(),
                    },
                );
            }
        }
        let mut vacuity_skipped = false;
        if check_vacuous {
            for decl in &program.declarations {
                if let Decl::Function {
                    name,
                    params,
                    precondition: Some(req),
                    span,
                    ..
                } = decl
                {
                    let remaining_ms = total_deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u64;
                    if z3_calls >= MAX_Z3_OBLIGATIONS || remaining_ms < 100 {
                        vacuity_skipped = true;
                        break;
                    }
                    let builder = FnSmtBuilder::new(
                        name,
                        params,
                        Some(req),
                        program.source.as_deref(),
                        &fn_sigs,
                    );
                    let logic = builder.select_logic();
                    let mut lines = Vec::new();
                    lines.push(format!("(set-logic {logic})"));
                    lines.extend(builder.declarations.iter().cloned());
                    lines.extend(builder.assumptions.iter().cloned());
                    lines.push("(check-sat)".to_string());
                    lines.push("(exit)".to_string());
                    let script = lines.join("\n");
                    z3_calls += 1;
                    if let SmtOutcome::Proved =
                        run_z3(&script, &builder.param_map, timeout_ms.min(remaining_ms))
                    {
                        // `run_z3` returns `Proved` on `unsat` — meaning `req` is contradictory!
                        vacuous += 1;
                        let line = line_for_offset(program.source.as_deref(), span.start);
                        obligations.push(ProofObligation {
                            function: name.clone(),
                            kind: "vacuity".to_string(),
                            target: None,
                            expr: format_contract_expr(req),
                            status: "vacuous".to_string(),
                            reason:
                                "precondition is unsatisfiable (vacuously proves any postcondition)"
                                    .to_string(),
                            line,
                            smt2: if include_smt2 { Some(script) } else { None },
                            counterexample: None,
                        });
                    }
                }
            }
            if !vacuity_skipped {
                evidence_facts.push("vc_non_vacuity_checked".to_string());
            } else {
                assumption_ledger.push("vacuity_check_budget_exceeded".to_string());
            }
        }
        assumption_ledger.push("unpinned_z3_path".to_string());
    } else {
        for decl in &program.declarations {
            if let Decl::Function { params, .. } = decl
                && params.iter().any(|p| matches!(p.ty, Type::Number))
            {
                has_fp = true;
                break;
            }
        }
    }

    if proved_interval > 0 {
        evidence_facts.push("interval_proved".to_string());
    }
    if proved_smt > 0 {
        evidence_facts.push("smt_proved".to_string());
    }
    if unproved > 0 {
        evidence_facts.push("runtime_fallback".to_string());
        assumption_ledger.push("runtime_checked_obligations".to_string());
    }
    if counterexamples > 0 || vacuous > 0 {
        evidence_facts.push("contradiction_observed".to_string());
    }
    if has_fp {
        assumption_ledger.push("fp_env_default_rne_unattested".to_string());
    }

    Ok(ProveReport {
        ok: unproved == 0 && counterexamples == 0 && vacuous == 0,
        solver: solver_label.to_string(),
        proved,
        proved_interval,
        proved_smt,
        counterexamples,
        vacuous,
        unproved,
        evidence_facts,
        assumption_ledger,
        obligations,
    })
}

/// Semantic contract implication check for `ilo diff --base <rev>`.
///
/// - When `is_precondition == true`: checks `old => new` (weakening a precondition is safe;
///   strengthening it is breaking).
/// - When `is_precondition == false` (`ens`): checks `new => old` (strengthening a postcondition
///   is safe; weakening it is a regression).
///
/// Returns `Some(true)` if Z3 proved the implication holds, `Some(false)` if Z3 found a
/// counterexample, or `None` if Z3 is unavailable or the expressions are outside the SMT fragment.
pub fn check_contract_implication(
    params: &[Param],
    return_type: &Type,
    old_expr: &Expr,
    new_expr: &Expr,
    is_precondition: bool,
    timeout_ms: u64,
) -> Option<bool> {
    if !z3_available() {
        return None;
    }
    let fn_sigs = HashMap::new();
    let mut builder = FnSmtBuilder::new("__diff", params, None, None, &fn_sigs);
    if !is_precondition && let Some(ret_sort) = smt_sort_for_type(return_type) {
        let ret_sym = smt_ident("ret");
        match ret_sort {
            SmtSort::Float64 => builder.uses_fp = true,
            SmtSort::Int => builder.uses_int = true,
            SmtSort::Bool => {}
        }
        builder
            .declarations
            .push(format!("(declare-const {ret_sym} {})", ret_sort.as_smt()));
        let rv = SmtVal {
            expr: ret_sym,
            sort: ret_sort,
        };
        builder.env.insert("ret".to_string(), rv.clone());
        builder.env.insert("result".to_string(), rv);
    }

    let old_val = builder.translate_expr(old_expr, None, 1, None)?;
    let new_val = builder.translate_expr(new_expr, None, 1, None)?;
    if old_val.sort != SmtSort::Bool || new_val.sort != SmtSort::Bool {
        return None;
    }

    let (premise, conclusion) = if is_precondition {
        (&old_val.expr, &new_val.expr)
    } else {
        (&new_val.expr, &old_val.expr)
    };
    let logic = builder.select_logic();
    let mut lines = Vec::new();
    lines.push(format!("(set-logic {logic})"));
    lines.extend(builder.declarations.iter().cloned());
    lines.extend(builder.assumptions.iter().cloned());
    // Negation of `(premise => conclusion)` is `(and premise (not conclusion))`.
    lines.push(format!("(assert (and {premise} (not {conclusion})))"));
    lines.push("(check-sat)".to_string());
    lines.push("(exit)".to_string());
    let script = lines.join("\n");

    match run_z3(&script, &builder.param_map, timeout_ms) {
        SmtOutcome::Proved => Some(true),
        SmtOutcome::Counterexample(_) => Some(false),
        SmtOutcome::Unknown(_) => None,
    }
}

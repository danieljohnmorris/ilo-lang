//! Whole-program static witness export (`ilo facts <file> [--json] [--compact]`),
//! inspired by FTLC's `--facts=facts.json`.
//!
//! Emits per-function:
//! - `fn_hash` and `def_sig_hash` (BLAKE3)
//! - Inferred & declared effect sigils
//! - Contract obligation statuses (`proved`, `runtime-checked`, etc.)
//! - Call-graph edges (`calls`, `called_by`)

use serde::{Deserialize, Serialize};

use crate::ast::{Decl, Program};
use crate::graph::{self, compute_def_sig_hash, compute_fn_hash};
use crate::interval::ContractObligation;
use crate::verify;

/// Per-function static witness record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionFact {
    pub name: String,
    pub fn_hash: String,
    pub def_sig_hash: String,
    pub effects_inferred: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects_declared: Option<Vec<String>>,
    pub calls: Vec<String>,
    pub called_by: Vec<String>,
    pub obligations: Vec<ContractObligation>,
}

/// Top-level `ilo facts --json` report (`schemaVersion: 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactsReport {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub ok: bool,
    pub file: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub functions: Vec<FunctionFact>,
}

/// Extract whole-program static witness facts from a verified `Program`.
pub fn extract_facts(file: &str, program: &Program, strict: bool) -> FactsReport {
    let verify_result = verify::verify_with_effects_strict(program, true, strict);
    let pg = graph::build_graph(program);

    // Map each function name to its declared side-effect sigils (e.g. `/fs`, `/http`, `/io`).
    let mut declared_sigils = std::collections::HashMap::<String, Vec<String>>::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            effect_sigils,
            ..
        } = decl
        {
            let sigils: Vec<String> = effect_sigils.iter().map(|s| s.to_string()).collect();
            declared_sigils.insert(name.clone(), sigils);
        }
    }

    // Compute transitive side-effect sigils for each function over the call graph.
    let mut functions = Vec::new();
    for decl in &program.declarations {
        if let Decl::Function { name, .. } = decl {
            let fn_hash = compute_fn_hash(decl);
            let def_sig_hash = compute_def_sig_hash(decl);
            let direct = declared_sigils.get(name).cloned().unwrap_or_default();
            let effects_declared = if direct.is_empty() {
                None
            } else {
                Some(direct.clone())
            };

            let mut inferred = std::collections::BTreeSet::<String>::new();
            let mut visited = std::collections::HashSet::<String>::new();
            let mut stack = vec![name.clone()];
            while let Some(curr) = stack.pop() {
                if !visited.insert(curr.clone()) {
                    continue;
                }
                if let Some(sigils) = declared_sigils.get(&curr) {
                    for s in sigils {
                        inferred.insert(s.clone());
                    }
                }
                if let Some(node) = pg.functions.get(&curr) {
                    for callee in &node.calls {
                        if !visited.contains(callee) {
                            stack.push(callee.clone());
                        }
                    }
                }
            }
            let effects_inferred: Vec<String> = inferred.into_iter().collect();
            let (calls, called_by) = pg
                .functions
                .get(name)
                .map(|n| {
                    (
                        n.calls.iter().cloned().collect(),
                        n.called_by.iter().cloned().collect(),
                    )
                })
                .unwrap_or_default();
            let obligations = verify_result
                .obligations
                .iter()
                .filter(|o| o.function == *name)
                .cloned()
                .collect();

            functions.push(FunctionFact {
                name: name.clone(),
                fn_hash,
                def_sig_hash,
                effects_inferred,
                effects_declared,
                calls,
                called_by,
                obligations,
            });
        }
    }

    let errors: Vec<String> = verify_result.errors.iter().map(|e| e.to_string()).collect();
    let warnings: Vec<String> = verify_result
        .warnings
        .iter()
        .map(|w| w.to_string())
        .collect();
    let ok = errors.is_empty() && (!strict || warnings.is_empty());

    FactsReport {
        schema_version: 1,
        ok,
        file: file.to_string(),
        errors,
        warnings,
        functions,
    }
}

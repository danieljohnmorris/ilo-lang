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
use crate::verify::{self, FnEffects};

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
    pub functions: Vec<FunctionFact>,
}

/// Extract whole-program static witness facts from a verified `Program`.
pub fn extract_facts(file: &str, program: &Program, strict: bool) -> FactsReport {
    let verify_result = verify::verify_with_effects_strict(program, true, strict);
    let pg = graph::build_graph(program);

    let mut fx_map = std::collections::HashMap::<String, &FnEffects>::new();
    for fx in &verify_result.effects {
        fx_map.insert(fx.name.clone(), fx);
    }

    let mut functions = Vec::new();
    for decl in &program.declarations {
        if let Decl::Function { name, .. } = decl {
            let fn_hash = compute_fn_hash(decl);
            let def_sig_hash = compute_def_sig_hash(decl);
            let (effects_inferred, effects_declared) = fx_map
                .get(name)
                .map(|fx| (fx.inferred.clone(), fx.declared.clone()))
                .unwrap_or_default();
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

    FactsReport {
        schema_version: 1,
        ok: verify_result.errors.is_empty(),
        file: file.to_string(),
        functions,
    }
}

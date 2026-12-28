use std::io::Write;
use std::process::{Command, Stdio};

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn track2a_diagnostic_fix_safety_and_envelope() {
    let d = ilo::diagnostic::Diagnostic::error("type mismatch")
        .with_code("ILO-T008")
        .with_expected_actual("n", "t");
    let env = ilo::diagnostic::json::render_envelope(false, &[d]);
    assert_eq!(env["schemaVersion"], 1);
    assert_eq!(env["ok"], false);
    let diag = &env["diagnostics"][0];
    assert_eq!(diag["code"], "ILO-T008");
    assert_eq!(diag["expected"], "n");
    assert_eq!(diag["actual"], "t");

    assert_eq!(
        ilo::diagnostic::classify_fix_safety(Some("ILO-P011")).as_str(),
        "format-only"
    );
    assert!(ilo::diagnostic::classify_fix_safety(Some("ILO-P011")).is_auto_safe());
    assert_eq!(
        ilo::diagnostic::classify_fix_safety(Some("ILO-T008")).as_str(),
        "api-changing"
    );
    assert!(!ilo::diagnostic::classify_fix_safety(Some("ILO-T008")).is_auto_safe());
    assert_eq!(
        ilo::diagnostic::classify_fix_safety(Some("ILO-W030")).as_str(),
        "requires-human-review"
    );
}

#[test]
fn track2b_auto_compact_agent_env_detection() {
    assert!(ilo::output_mode::resolve_compact_json_with(
        false,
        false,
        |k| (k == "CLAUDECODE").then(|| "1".to_string())
    ));
    assert!(ilo::output_mode::resolve_compact_json_with(
        false,
        false,
        |k| (k == "CODEX_SANDBOX").then(|| "1".to_string())
    ));
    assert!(!ilo::output_mode::resolve_compact_json_with(
        false,
        false,
        |k| matches!(k, "CI" | "TERM").then(|| "1".to_string())
    ));
    assert!(ilo::output_mode::resolve_compact_json_with(
        true,
        false,
        |_| Some("full".to_string())
    ));
    assert!(!ilo::output_mode::resolve_compact_json_with(
        false,
        true,
        |_| Some("1".to_string())
    ));
}

#[test]
fn track2c_vacuity_and_assumption_ledger_in_ilo_prove() {
    if !ilo::smt::z3_available() {
        eprintln!("skipping z3 vacuity test: z3 not installed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vacuous.@");
    // Contradictory precondition: x > 0 && x < 0
    std::fs::write(&path, "bad x:I64>I64 req & (>x 0) (<x 0) ens >ret 100;x\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--solver", "z3", "--json"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "vacuous precondition must fail closed"
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert!(json["vacuous"].as_u64().unwrap() >= 1);
    let facts = json["evidence_facts"].as_array().unwrap();
    assert!(facts.iter().any(|v| v == "contradiction_observed"));
    assert!(facts.iter().any(|v| v == "vc_non_vacuity_checked"));
    let ledger = json["assumption_ledger"].as_array().unwrap();
    assert!(ledger.iter().any(|v| v == "unpinned_z3_path"));
}

#[test]
fn track2d_graph_slice_hashes_and_speculative_mcp_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.@");
    std::fs::write(&path, "dbl x:n>n;*x 2\nmain>n;dbl 5\n").unwrap();

    let mut child = Command::new(ilo_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"ilo_graph_slice","arguments":{{"path":"{}","target_fn":"dbl"}}}}}}"#,
            path.to_str().unwrap()
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"ilo_speculative_check","arguments":{{"source":"f x:n>n;+x 1\n","proposed":"f x:n>n;+x \"bad\"\n"}}}}}}"#
        )
        .unwrap();
    }

    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 3, "expected 3 JSON-RPC replies:\n{stdout}");

    let list: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "ilo_speculative_check"));

    let slice_resp: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    let slice_text = slice_resp["result"]["content"][0]["text"].as_str().unwrap();
    let slice_json: serde_json::Value = serde_json::from_str(slice_text).unwrap();
    assert!(slice_json["slice"]["fn_hash"].as_str().unwrap().len() == 64);
    assert!(slice_json["slice"]["def_sig_hash"].as_str().unwrap().len() == 64);

    let spec_resp: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
    let spec_text = spec_resp["result"]["content"][0]["text"].as_str().unwrap();
    let spec_json: serde_json::Value = serde_json::from_str(spec_text).unwrap();
    assert_eq!(spec_json["touched_disk"], false);
    assert_eq!(spec_json["ok_before"], true);
    assert_eq!(spec_json["ok_after"], false);
    assert!(
        !spec_json["added_diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

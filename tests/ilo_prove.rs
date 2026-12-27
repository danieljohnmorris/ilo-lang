use std::io::Write;
use std::process::{Command, Stdio};

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn ilo_prove_interval_only_passes_without_external_solver() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proved.@");
    std::fs::write(&path, "pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n").unwrap();

    let out = Command::new(ilo_bin())
        .args([
            "prove",
            path.to_str().unwrap(),
            "--solver",
            "none",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "expected exit 0, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["solver"], "interval-only");
    assert!(json["proved_interval"].as_u64().unwrap() >= 1);
    assert_eq!(json["proved_smt"], 0);
    assert_eq!(json["unproved"], 0);
    assert_eq!(json["verify_errors"], 0);
    assert!(json["effects"].is_array());
}

#[test]
fn ilo_prove_smt2_emits_real_vcs_without_placeholder_stubs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("smt.@");
    std::fs::write(&path, "pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n").unwrap();

    let out = Command::new(ilo_bin())
        .args([
            "prove",
            path.to_str().unwrap(),
            "--solver",
            "none",
            "--smt2",
        ])
        .output()
        .unwrap();

    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("(set-logic QF_LRA)"));
    assert!(stdout.contains("(declare-const v_x Real)"));
    assert!(stdout.contains("(assert (> v_x 0.0))"));
    assert!(stdout.contains("(assert (not (> (+ v_x 1.0) 0.0)))"));
    assert!(stdout.contains("(check-sat)"));
    assert!(stdout.contains("(exit)"));
    assert!(
        !stdout.contains("ob_1_holds"),
        "must not emit placeholder stub booleans:\n{stdout}"
    );
}

#[test]
fn ilo_prove_z3_discharges_nonlinear_contract_interval_cannot_prove() {
    if !ilo::smt::z3_available() {
        eprintln!("skipping z3 test: z3 not installed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel.@");
    // Interval arithmetic loses correlation across `(a + b) - b = a` for unconstrained a, b,
    // whereas Z3 QF_LRA discharges it statically.
    std::fs::write(&path, "cancel a:n b:n>n ens =ret a;- (+a b) b\n").unwrap();

    // First confirm interval-only leaves it unproved.
    let interval_out = Command::new(ilo_bin())
        .args([
            "prove",
            path.to_str().unwrap(),
            "--solver",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!interval_out.status.success());
    let interval_json: serde_json::Value = serde_json::from_slice(&interval_out.stdout).unwrap();
    assert_eq!(interval_json["ok"], false);
    assert_eq!(interval_json["unproved"], 1);

    // Now prove with Z3 hybrid.
    let z3_out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--solver", "z3", "--json"])
        .output()
        .unwrap();
    assert!(
        z3_out.status.success(),
        "expected z3 to prove x*x >= 0\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&z3_out.stdout),
        String::from_utf8_lossy(&z3_out.stderr)
    );
    let z3_json: serde_json::Value = serde_json::from_slice(&z3_out.stdout).unwrap();
    assert_eq!(z3_json["ok"], true);
    assert_eq!(z3_json["solver"], "z3");
    assert_eq!(z3_json["proved_smt"], 1);
    assert_eq!(z3_json["unproved"], 0);
    assert_eq!(z3_json["obligations"][0]["status"], "proved-smt");
}

#[test]
fn ilo_prove_z3_returns_concrete_counterexample_for_buggy_contract() {
    if !ilo::smt::z3_available() {
        eprintln!("skipping z3 test: z3 not installed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("buggy.@");
    // Buggy postcondition: x + 1 is NOT always > 0 when x is unconstrained.
    std::fs::write(&path, "bad x:n>n ens >ret 0;+x 1\n").unwrap();

    let json_out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--solver", "z3", "--json"])
        .output()
        .unwrap();
    assert!(!json_out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["counterexamples"], 1);
    assert_eq!(json["obligations"][0]["status"], "counterexample");
    let ce = json["obligations"][0]["counterexample"]
        .as_object()
        .expect("counterexample map");
    assert!(ce.contains_key("x"), "counterexample must bind x: {ce:?}");
    let x_val: f64 = ce["x"].as_str().unwrap().parse().unwrap();
    assert!(
        x_val + 1.0 <= 0.0,
        "counterexample x={x_val} must actually violate x+1 > 0"
    );

    // Human-readable output should print the counterexample clearly.
    let human_out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--solver", "z3"])
        .output()
        .unwrap();
    assert!(!human_out.status.success());
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(human_stdout.contains("[counterexample]"));
    assert!(human_stdout.contains("counterexample: x="));
}

#[test]
fn ilo_mcp_exposes_ilo_prove_tool() {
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
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"ilo_prove","arguments":{{"source":"pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n","solver":"none"}}}}}}"#
        )
        .unwrap();
    }

    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 2, "expected 2 JSON-RPC responses:\n{stdout}");

    let list_resp: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "ilo_prove"),
        "tools/list must include ilo_prove"
    );

    let call_resp: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(call_resp["result"]["isError"], false);
    let inner_text = call_resp["result"]["content"][0]["text"].as_str().unwrap();
    let inner: serde_json::Value = serde_json::from_str(inner_text).unwrap();
    assert_eq!(inner["ok"], true);
    assert!(inner["proved_interval"].as_u64().unwrap() >= 1);
}

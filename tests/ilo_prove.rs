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
fn ilo_prove_smt2_emits_real_vcs_with_reset_and_single_exit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("smt.@");
    std::fs::write(
        &path,
        "pos x:I64>I64 req >x 0 ens >ret 0;+x 1\nmain>I64;pos 5\n",
    )
    .unwrap();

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
    assert!(stdout.contains("(set-logic QF_LIA)"));
    assert!(stdout.contains("(declare-const v_x Int)"));
    assert!(stdout.contains("(assert (> v_x 0))"));
    assert!(stdout.contains("(assert (not (> (+ v_x 1) 0)))"));
    assert!(stdout.contains("(reset)"));
    assert_eq!(
        stdout.matches("(exit)").count(),
        1,
        "must emit exactly one trailing (exit) so Z3 checks every VC:\n{stdout}"
    );
    assert!(
        !stdout.contains("ob_1_holds"),
        "must not emit placeholder stub booleans:\n{stdout}"
    );
}

#[test]
fn ilo_prove_z3_discharges_exact_int_identity_and_catches_fp_rounding() {
    if !ilo::smt::z3_available() {
        eprintln!("skipping z3 test: z3 not installed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();

    // 1. Exact I64 arithmetic: `(a + b) - b = a` cannot be proved by interval.rs alone,
    //    but Z3 QF_LIA proves it soundly.
    let int_path = dir.path().join("cancel_i64.@");
    std::fs::write(&int_path, "cancel a:I64 b:I64>I64 ens =ret a;- (+a b) b\n").unwrap();

    let interval_out = Command::new(ilo_bin())
        .args([
            "prove",
            int_path.to_str().unwrap(),
            "--solver",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!interval_out.status.success());
    let interval_json: serde_json::Value = serde_json::from_slice(&interval_out.stdout).unwrap();
    assert_eq!(interval_json["unproved"], 1);

    let z3_out = Command::new(ilo_bin())
        .args([
            "prove",
            int_path.to_str().unwrap(),
            "--solver",
            "z3",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        z3_out.status.success(),
        "expected z3 to prove exact I64 identity\nstdout:\n{}",
        String::from_utf8_lossy(&z3_out.stdout)
    );
    let z3_json: serde_json::Value = serde_json::from_slice(&z3_out.stdout).unwrap();
    assert_eq!(z3_json["ok"], true);
    assert_eq!(z3_json["proved_smt"], 1);
    assert_eq!(z3_json["obligations"][0]["status"], "proved-smt");

    // 2. IEEE-754 `n` (Float64): `(a + b) - b = a` is FALSE due to rounding/NaN;
    //    Z3 QF_FP must NOT falsely prove it and instead return a counterexample.
    let fp_path = dir.path().join("cancel_fp.@");
    std::fs::write(&fp_path, "cancel a:n b:n>n ens =ret a;- (+a b) b\n").unwrap();
    let fp_out = Command::new(ilo_bin())
        .args([
            "prove",
            fp_path.to_str().unwrap(),
            "--solver",
            "z3",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!fp_out.status.success());
    let fp_json: serde_json::Value = serde_json::from_slice(&fp_out.stdout).unwrap();
    assert_eq!(fp_json["ok"], false);
    assert_eq!(fp_json["obligations"][0]["status"], "counterexample");
}

#[test]
fn ilo_prove_z3_returns_concrete_counterexample_for_buggy_contract() {
    if !ilo::smt::z3_available() {
        eprintln!("skipping z3 test: z3 not installed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("buggy.@");
    std::fs::write(&path, "bad x:I64>I64 ens >ret 0;+x 1\n").unwrap();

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
    let x_val: i64 = ce["x"].as_str().unwrap().parse().unwrap();
    assert!(
        x_val < 0,
        "counterexample x={x_val} must actually violate x+1 > 0"
    );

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
fn ilo_prove_soundness_regressions_loops_recursive_contracts_and_strict() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Loop mutation must fail closed (never falsely proved using pre-loop binding).
    let loop_path = dir.path().join("loop.@");
    std::fs::write(&loop_path, "f>I64 ens >ret 0;v=1;@idx 0..1{v=-1};v\n").unwrap();
    let loop_out = Command::new(ilo_bin())
        .args([
            "prove",
            loop_path.to_str().unwrap(),
            "--solver",
            "auto",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!loop_out.status.success());
    let loop_json: serde_json::Value = serde_json::from_slice(&loop_out.stdout).unwrap();
    assert_eq!(loop_json["ok"], false);
    assert_eq!(loop_json["proved_smt"], 0);

    // 2. Recursive contract must not stack-overflow.
    let rec_path = dir.path().join("rec.@");
    std::fs::write(&rec_path, "f x:n>n ens =(f x) (f x);x\n").unwrap();
    let rec_out = Command::new(ilo_bin())
        .args([
            "prove",
            rec_path.to_str().unwrap(),
            "--solver",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rec_out.status.code().is_some(),
        "recursive contract must not crash process"
    );

    // 3. `--strict` must fail on non-W030 warnings (e.g. ILO-T032 bare fmt).
    let strict_path = dir.path().join("strict.@");
    std::fs::write(&strict_path, "f v:n>n;fmt \"v={}\" v;v\n").unwrap();
    let strict_out = Command::new(ilo_bin())
        .args([
            "prove",
            strict_path.to_str().unwrap(),
            "--strict",
            "--solver",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!strict_out.status.success());
    let strict_json: serde_json::Value = serde_json::from_slice(&strict_out.stdout).unwrap();
    assert_eq!(strict_json["ok"], false);
    assert!(strict_json["strict_warnings"].as_u64().unwrap() >= 1);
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

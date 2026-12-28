use std::process::Command;

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn ilo_facts_json_emits_hashes_effects_calls_and_obligations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.@");
    std::fs::write(&path, "pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["facts", path.to_str().unwrap(), "--json", "--compact"])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "expected exit 0\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "--compact must emit single-line JSON:\n{stdout}"
    );
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["ok"], true);
    let fns = json["functions"].as_array().unwrap();
    assert_eq!(fns.len(), 2);

    let pos = fns.iter().find(|f| f["name"] == "pos").unwrap();
    assert_eq!(pos["fn_hash"].as_str().unwrap().len(), 64);
    assert_eq!(pos["def_sig_hash"].as_str().unwrap().len(), 64);
    assert!(!pos["obligations"].as_array().unwrap().is_empty());
    assert!(
        pos["called_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "main")
    );

    let main_fn = fns.iter().find(|f| f["name"] == "main").unwrap();
    assert!(
        main_fn["calls"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "pos")
    );
}

#[test]
fn ilo_prove_compact_flag_emits_single_line_json() {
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
            "--compact",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "expected single-line compact JSON:\n{stdout}"
    );
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(json["ok"], true);
}

#[test]
fn ilo_prove_no_check_vacuous_skips_vacuity_gate() {
    if !ilo::smt::z3_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vac.@");
    std::fs::write(&path, "bad x:I64>I64 req & (>x 0) (<x 0) ens >ret 100;x\n").unwrap();

    let out = Command::new(ilo_bin())
        .args([
            "prove",
            path.to_str().unwrap(),
            "--solver",
            "z3",
            "--no-check-vacuous",
            "--json",
        ])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["vacuous"], 0);
}

use std::process::Command;

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn ilo_prove_passes_when_contracts_are_statically_proved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proved.@");
    std::fs::write(&path, "pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--json"])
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
    assert!(json["proved"].as_u64().unwrap() >= 1);
    assert_eq!(json["unproved"], 0);
    assert_eq!(json["verify_errors"], 0);
    assert!(json["effects"].is_array());
}

#[test]
fn ilo_prove_fails_closed_when_obligation_is_unproved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unproved.@");
    std::fs::write(&path, "pos x:n>n req >x 0;x\ncaller y:n>n;pos y\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "expected non-zero exit for unproved obligation\nstdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert!(json["unproved"].as_u64().unwrap() >= 1);
}

#[test]
fn ilo_prove_smt2_emits_valid_smtlib2_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("smt.@");
    std::fs::write(&path, "pos x:n>n req >x 0 ens >ret 0;+x 1\nmain>n;pos 5\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["prove", path.to_str().unwrap(), "--smt2"])
        .output()
        .unwrap();

    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("(set-logic QF_LIA)"));
    assert!(stdout.contains("(check-sat)"));
    assert!(stdout.contains("(exit)"));
}

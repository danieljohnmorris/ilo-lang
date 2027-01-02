//! Integration tests for Phase 3 verifiable wire capsules:
//! `ilo pack`, `ilo verify-capsule`, and `ilo exec --capsule`.

use std::io::Write;
use std::process::{Command, Stdio};

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn wire_capsule_pack_verify_exec_pure_and_stdin_workflows() {
    let td = tempfile::TempDir::new().unwrap();
    let signing_env = "ILO_TEST_CAPSULE_SIGNING_KEY";
    let signing_secret = "super-secret-wire-capsule-signing-key-2027";

    // 1. Pack an `ilo-clear` (.iloc) pure program with --prove and HMAC signature.
    let pure_src = td.path().join("double_pos.iloc");
    let pure_cap = td.path().join("double_pos.ilocap.json");
    std::fs::write(
        &pure_src,
        "fn double_pos(x: num) -> num requires x >= 0 ensures result >= 0 {\n  x + x\n}\n\nfn main(x: num) -> num requires x >= 0 {\n  double_pos(x)\n}\n",
    )
    .unwrap();

    let pack_out = Command::new(ilo_bin())
        .env(signing_env, signing_secret)
        .args([
            "pack",
            pure_src.to_str().unwrap(),
            "--prove",
            "--solver",
            "none",
            "--sign-key-env",
            signing_env,
            "-o",
            pure_cap.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pack_out.status.success(),
        "ilo pack pure .iloc failed: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );

    let cap_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pure_cap).unwrap()).unwrap();
    assert_eq!(cap_json["schemaVersion"], 1);
    assert_eq!(cap_json["capabilities"]["pure"], true);
    let dense = cap_json["source_dense"].as_str().unwrap();
    assert!(dense.contains("double-pos"));
    // Contracts (`req` / `ens`) MUST survive canonicalization into `source_dense`
    // and be checked by `--prove` (non-empty obligations, interval-proved).
    assert!(
        dense.contains("req") && dense.contains("ens"),
        "expected contracts to survive pack canonicalization, got:\n{dense}"
    );
    assert!(
        cap_json["proof"]["obligations"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "expected --prove to produce contract obligations, got: {}",
        cap_json["proof"]
    );
    assert_eq!(cap_json["proof"]["verdict"], "proved");
    assert!(cap_json["proof"]["assumption_ledger"].is_array());
    assert_eq!(cap_json["signature"]["algorithm"], "hmac-sha256");

    // 2. Verify with --require-pure and --json
    let verify_out = Command::new(ilo_bin())
        .env(signing_env, signing_secret)
        .args([
            "verify-capsule",
            pure_cap.to_str().unwrap(),
            "--sign-key-env",
            signing_env,
            "--require-pure",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        verify_out.status.success(),
        "verify-capsule failed: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_out.stdout),
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&verify_out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["signed"], true);
    assert_eq!(report["signature_verified"], true);
    assert_eq!(report["pure"], true);

    // 3. Execute pure capsule via `ilo exec --capsule`
    let exec_out = Command::new(ilo_bin())
        .env(signing_env, signing_secret)
        .args([
            "exec",
            "--capsule",
            pure_cap.to_str().unwrap(),
            "--sign-key-env",
            signing_env,
            "--require-pure",
            "main",
            "85",
        ])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "ilo exec pure capsule failed: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&exec_out.stdout).trim(), "170");

    // 4. Stdin-reading capsule: fails closed without --allow-io=stdin, succeeds with it.
    let stdin_src = td.path().join("upper_stdin.iloc");
    let stdin_cap = td.path().join("upper_stdin.ilocap.json");
    std::fs::write(
        &stdin_src,
        "fn main() -> text /io {\n  let raw = rdin().unwrap_or(\"\");\n  raw.trim().upper()\n}\n",
    )
    .unwrap();
    let pack_stdin = Command::new(ilo_bin())
        .args([
            "pack",
            stdin_src.to_str().unwrap(),
            "-o",
            stdin_cap.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pack_stdin.status.success(),
        "pack stdin capsule failed: {}",
        String::from_utf8_lossy(&pack_stdin.stderr)
    );

    // Without --allow-io=stdin -> MUST fail closed BEFORE executing.
    let denied_stdin = Command::new(ilo_bin())
        .args(["exec", "--capsule", stdin_cap.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !denied_stdin.status.success(),
        "stdin capsule without --allow-io=stdin MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&denied_stdin.stderr).contains("io:stdin"),
        "expected io:stdin denial, got: {}",
        String::from_utf8_lossy(&denied_stdin.stderr)
    );

    // With --allow-io=stdin -> succeeds and transforms stdin.
    let mut child = Command::new(ilo_bin())
        .args([
            "exec",
            "--capsule",
            stdin_cap.to_str().unwrap(),
            "--allow-io=stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"hello wire capsule\n")
        .unwrap();
    let ok_stdin = child.wait_with_output().unwrap();
    assert!(
        ok_stdin.status.success(),
        "stdin capsule with --allow-io=stdin failed: {}",
        String::from_utf8_lossy(&ok_stdin.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ok_stdin.stdout).trim(),
        "HELLO WIRE CAPSULE"
    );
}

#[test]
fn wire_capsule_security_negative_cases_fail_closed() {
    let td = tempfile::TempDir::new().unwrap();
    let signing_env = "ILO_TEST_CAPSULE_NEG_KEY";
    let signing_secret = "another-secret-wire-capsule-key-2027-xyz";
    let wrong_secret = "wrong-signing-key-value-2027-xxxxxxxxxxx";

    // Pack a signed filesystem-reading capsule.
    let fs_src = td.path().join("read_secret.iloc");
    let fs_cap = td.path().join("read_secret.ilocap.json");
    std::fs::write(
        &fs_src,
        "fn main() -> text /fs { read_file(\"/etc/passwd\").unwrap_or(\"blocked\") }\n",
    )
    .unwrap();
    let pack = Command::new(ilo_bin())
        .env(signing_env, signing_secret)
        .args([
            "pack",
            fs_src.to_str().unwrap(),
            "--sign-key-env",
            signing_env,
            "-o",
            fs_cap.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(pack.status.success());

    // 1. Bad signature key MUST fail closed.
    let bad_key = Command::new(ilo_bin())
        .env(signing_env, wrong_secret)
        .args([
            "verify-capsule",
            fs_cap.to_str().unwrap(),
            "--sign-key-env",
            signing_env,
        ])
        .output()
        .unwrap();
    assert!(
        !bad_key.status.success(),
        "wrong HMAC key MUST fail verify-capsule"
    );
    assert!(
        String::from_utf8_lossy(&bad_key.stderr).contains("signature verification failed"),
        "expected signature error, got: {}",
        String::from_utf8_lossy(&bad_key.stderr)
    );

    // 2. Signed capsule verified WITHOUT key MUST fail closed (cannot silently skip signature).
    let missing_key = Command::new(ilo_bin())
        .args(["verify-capsule", fs_cap.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !missing_key.status.success(),
        "signed capsule without key MUST fail closed"
    );

    // 3. Tampered `source_dense` MUST fail closed.
    let mut tampered: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fs_cap).unwrap()).unwrap();
    tampered["source_dense"] = serde_json::json!("main>t;\"tampered\"");
    let tampered_path = td.path().join("tampered_src.ilocap.json");
    std::fs::write(
        &tampered_path,
        serde_json::to_string_pretty(&tampered).unwrap(),
    )
    .unwrap();
    let tampered_res = Command::new(ilo_bin())
        .env(signing_env, signing_secret)
        .args([
            "verify-capsule",
            tampered_path.to_str().unwrap(),
            "--sign-key-env",
            signing_env,
        ])
        .output()
        .unwrap();
    assert!(!tampered_res.status.success());

    // 4. Capability-lying unsigned capsule (claims pure:true / required_effects:[] while source calls `rd`)
    //    MUST fail closed BEFORE execution!
    let unsigned_cap_path = td.path().join("unsigned_fs.ilocap.json");
    let pack_unsigned = Command::new(ilo_bin())
        .args([
            "pack",
            fs_src.to_str().unwrap(),
            "-o",
            unsigned_cap_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(pack_unsigned.status.success());
    let mut lying: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&unsigned_cap_path).unwrap()).unwrap();
    lying["capabilities"]["pure"] = serde_json::json!(true);
    lying["capabilities"]["required_effects"] = serde_json::json!([]);
    let lying_path = td.path().join("lying.ilocap.json");
    std::fs::write(&lying_path, serde_json::to_string_pretty(&lying).unwrap()).unwrap();

    let lying_verify = Command::new(ilo_bin())
        .args([
            "verify-capsule",
            lying_path.to_str().unwrap(),
            "--require-pure",
        ])
        .output()
        .unwrap();
    assert!(
        !lying_verify.status.success(),
        "capability-lying capsule MUST fail verify-capsule"
    );
    assert!(
        String::from_utf8_lossy(&lying_verify.stderr).contains("capability lie detected"),
        "expected capability lie diagnostic, got: {}",
        String::from_utf8_lossy(&lying_verify.stderr)
    );

    let lying_exec = Command::new(ilo_bin())
        .args(["exec", "--capsule", lying_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !lying_exec.status.success(),
        "capability-lying capsule MUST fail ilo exec --capsule before execution"
    );

    // 5. Honest `fs` capsule MUST fail closed when operator omits `--allow-fs` / `--allow-read`.
    let denied_fs_exec = Command::new(ilo_bin())
        .args(["exec", "--capsule", unsigned_cap_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !denied_fs_exec.status.success(),
        "fs capsule without --allow-fs MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&denied_fs_exec.stderr).contains("capsule requires 'fs'"),
        "expected missing fs grant error, got: {}",
        String::from_utf8_lossy(&denied_fs_exec.stderr)
    );

    // 6. Infinite-loop capsule MUST be halted by `--max-steps`.
    let loop_src = td.path().join("spin.@");
    let loop_cap = td.path().join("spin.ilocap.json");
    std::fs::write(&loop_src, "main>n;i=0;wh >=i 0{i=+i 1};i\n").unwrap();
    let pack_loop = Command::new(ilo_bin())
        .args([
            "pack",
            loop_src.to_str().unwrap(),
            "--max-steps",
            "500",
            "-o",
            loop_cap.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pack_loop.status.success(),
        "pack_loop failed: {}",
        String::from_utf8_lossy(&pack_loop.stderr)
    );
    let exec_loop = Command::new(ilo_bin())
        .args(["exec", "--capsule", loop_cap.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !exec_loop.status.success(),
        "runaway loop capsule MUST abort via max_steps"
    );
    assert!(
        String::from_utf8_lossy(&exec_loop.stderr).contains("ILO-R018"),
        "expected ILO-R018 step budget abort, got: {}",
        String::from_utf8_lossy(&exec_loop.stderr)
    );

    // 7. Unsigned capsule forging `proved-smt` / `proved` verdict on an unproved
    //    obligation MUST fail closed with ILO-CAP-018.
    let unproved_src = td.path().join("unproved_contract.iloc");
    let unproved_cap = td.path().join("unproved_contract.ilocap.json");
    std::fs::write(
        &unproved_src,
        "fn f(x: num, y: num) -> num ensures result >= 0 { x - y }\nfn main() -> num { f(5, 2) }\n",
    )
    .unwrap();
    let pack_unproved = Command::new(ilo_bin())
        .args([
            "pack",
            unproved_src.to_str().unwrap(),
            "--prove",
            "--solver",
            "none",
            "-o",
            unproved_cap.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pack_unproved.status.success(),
        "pack_unproved failed: {}",
        String::from_utf8_lossy(&pack_unproved.stderr)
    );
    let mut forged_proof: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&unproved_cap).unwrap()).unwrap();
    let n_obs = forged_proof["proof"]["obligations"]
        .as_array()
        .unwrap()
        .len();
    assert!(n_obs >= 1, "expected at least 1 unproved obligation");
    for ob in forged_proof["proof"]["obligations"].as_array_mut().unwrap() {
        ob["status"] = serde_json::json!("proved-smt");
    }
    forged_proof["proof"]["solver"] = serde_json::json!("z3");
    forged_proof["proof"]["ok"] = serde_json::json!(true);
    forged_proof["proof"]["verdict"] = serde_json::json!("proved");
    forged_proof["proof"]["proved"] = serde_json::json!(n_obs);
    forged_proof["proof"]["proved_interval"] = serde_json::json!(0);
    forged_proof["proof"]["proved_smt"] = serde_json::json!(n_obs);
    forged_proof["proof"]["unproved"] = serde_json::json!(0);
    let forged_path = td.path().join("forged_smt.ilocap.json");
    std::fs::write(
        &forged_path,
        serde_json::to_string_pretty(&forged_proof).unwrap(),
    )
    .unwrap();
    let forged_verify = Command::new(ilo_bin())
        .args(["verify-capsule", forged_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !forged_verify.status.success(),
        "forged proved-smt on unsigned capsule MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&forged_verify.stderr).contains("ILO-CAP-018"),
        "expected ILO-CAP-018 for forged proved-smt, got: {}",
        String::from_utf8_lossy(&forged_verify.stderr)
    );

    // 8. Tampering with embedded `facts` (`calls` / `obligations`) in an unsigned
    //    capsule MUST fail closed with ILO-CAP-017.
    let mut forged_facts: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&unproved_cap).unwrap()).unwrap();
    for f in forged_facts["facts"]["functions"].as_array_mut().unwrap() {
        f["calls"] = serde_json::json!([]);
    }
    let forged_facts_path = td.path().join("forged_facts.ilocap.json");
    std::fs::write(
        &forged_facts_path,
        serde_json::to_string_pretty(&forged_facts).unwrap(),
    )
    .unwrap();
    let forged_facts_verify = Command::new(ilo_bin())
        .args(["verify-capsule", forged_facts_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !forged_facts_verify.status.success(),
        "tampered facts.functions.calls MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&forged_facts_verify.stderr).contains("ILO-CAP-017"),
        "expected ILO-CAP-017 for tampered facts, got: {}",
        String::from_utf8_lossy(&forged_facts_verify.stderr)
    );
}

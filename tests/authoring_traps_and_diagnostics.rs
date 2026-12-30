//! Regression tests for high-frequency LLM authoring traps uncovered in
//! Experiment J traces:
//! 1. Local variables shadowing builtin names (`sum`, `len`, etc.) in prefix
//!    binops, call arguments, and braceless guards (while `sum = sum xs` still
//!    calls the builtin on the RHS).
//! 2. Prefix assignment slips (`=s +a b`) producing exact, auto-applicable
//!    `fix_plan` edits (`s = +a b`) without cascading noise or bogus typo
//!    replacements, while leaving infix `s == 5` / `== s 5` untouched.
//! 3. Infix `&` / `|` after guard conditions producing targeted prefix-operator
//!    guidance instead of misleading brace errors.
//! 4. Nested `?h` ternaries in the `then`-branch (both valid 3-operand form and
//!    crisp missing-else error with non-zero span, preserving 2-operand `?h a b`
//!    when `h` is a local bool).

use std::process::Command;

fn ilo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ilo"))
}

fn check_json(tag: &str, src: &str) -> (bool, serde_json::Value) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join(format!("{tag}.@"));
    std::fs::write(&path, src).expect("write src");
    let out = ilo()
        .args(["check", "--json", "--no-compact", path.to_str().unwrap()])
        .output()
        .expect("run ilo check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let json: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: invalid check --json stdout: {e}\nstdout={stdout}"));
    (out.status.success(), json)
}

#[test]
fn local_binding_shadows_builtin_in_prefix_ops_and_calls() {
    let src = r#"
checked-add a:n b:n>t
  sum = + a b
  > sum 2147483647 "ERR:overflow"
  < sum -2147483648 "ERR:underflow"
  str sum
sum-plus-one xs:L n>n
  sum = sum xs
  >= sum 100 sum
  + sum 1
brace-let-len x:n>n
  len = >x 0{+len [1 2] 1}{0}
  len
list-shadow>L n
  sum = 7
  [sum 5]
add2 x:n y:n>n; + x y
main>t
  a = checked-add 2 3
  b = checked-add 2147483647 1
  c = checked-add -2147483648 -1
  d = sum-plus-one [10 20 30]
  f = brace-let-len 1
  g = sum (list-shadow)
  sum = 7
  e = add2 sum 5
  cat [a b c (str d) (str e) (str f) (str g)] "|"
"#;
    let (ok, json) = check_json("sum_shadow", src);
    assert!(ok, "expected sum shadowing to pass check: {json}");
    assert_eq!(json["ok"], true);

    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("sum_shadow.@");
    std::fs::write(&path, src).expect("write");
    let run = ilo().arg(&path).output().expect("run");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "5|ERR:overflow|ERR:underflow|61|12|3|12"
    );
}

#[test]
fn prefix_assignment_slip_emits_exact_fix_plan_and_auto_fixes() {
    let src = r#"checked-add a:n b:n>t;=s +a b;=lo - 2147483648;?h >s 2147483647 "ERR:overflow" ?h >lo s "ERR:underflow" (str s)
"#;
    let (ok, json) = check_json("prefix_assign", src);
    assert!(!ok, "prefix assignment slip must fail check");
    let diags = json["diagnostics"].as_array().expect("diagnostics array");
    assert_eq!(
        diags.len(),
        2,
        "expected exactly 2 diagnostics (no cascading undefined-var errors): {json}"
    );
    assert_eq!(diags[0]["code"], "ILO-T004");
    assert!(
        diags[0]["message"]
            .as_str()
            .unwrap()
            .contains("parsed as equality check, not assignment")
    );
    let edit0 = &diags[0]["fix_plan"]["edits"][0];
    assert_eq!(edit0["before"], "=s +a b");
    assert_eq!(edit0["after"], "s = +a b");
    assert_eq!(edit0["applies"], true);

    let edit1 = &diags[1]["fix_plan"]["edits"][0];
    assert_eq!(edit1["before"], "=lo - 2147483648");
    assert_eq!(edit1["after"], "lo = - 2147483648");
    assert_eq!(edit1["applies"], true);

    // Verify `ilo fix --write` mechanically repairs the file so `ilo check` passes.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("fixme.@");
    std::fs::write(&path, src).expect("write");
    let fix = ilo()
        .args(["fix", "--write", path.to_str().unwrap()])
        .output()
        .expect("ilo fix --write");
    assert!(
        fix.status.success(),
        "ilo fix --write failed: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let recheck = ilo()
        .args(["check", path.to_str().unwrap()])
        .output()
        .expect("recheck");
    assert!(
        recheck.status.success(),
        "recheck after ilo fix --write failed:\nfixed={}\nstderr={}",
        std::fs::read_to_string(&path).unwrap(),
        String::from_utf8_lossy(&recheck.stderr)
    );
}

#[test]
fn infix_and_double_eq_on_undefined_var_never_corrupt_fix_plan() {
    for (tag, src) in [
        ("infix_eq", "f a:n>b; s == 5\n"),
        ("double_eq", "f a:n>b; == s 5\n"),
    ] {
        let (ok, json) = check_json(tag, src);
        assert!(!ok);
        let diags = json["diagnostics"].as_array().expect("diagnostics");
        assert!(!diags.is_empty());
        assert!(
            !diags[0]["message"]
                .as_str()
                .unwrap()
                .contains("not assignment"),
            "{tag}: should not misclassify as prefix assignment: {json}"
        );
        // Must not emit a multi-token corrupted edit replacing `s == 5` with `a`.
        if let Some(edits) = diags[0]["fix_plan"]["edits"].as_array() {
            for e in edits {
                let before = e["before"].as_str().unwrap_or("");
                assert!(
                    !before.contains(' '),
                    "{tag}: fix_plan must not replace multi-token span '{before}': {json}"
                );
            }
        }
    }
}

#[test]
fn infix_boolean_in_guard_emits_prefix_operator_hint() {
    let dangling = r#"auth-decision failures:n previous:n current:n>t;diff=-current previous;>=failures 5 & <diff 3600 "locked" "allowed"
"#;
    let (ok, json) = check_json("infix_amp_dangling", dangling);
    assert!(!ok);
    let d = &json["diagnostics"][0];
    assert_eq!(d["code"], "ILO-P016");
    assert!(
        d["message"].as_str().unwrap().contains("infix `&`"),
        "expected infix `&` message: {json}"
    );
    assert!(
        d["suggestion"]
            .as_str()
            .unwrap()
            .contains("put `&` before BOTH conditions"),
        "expected prefix `&` hint: {json}"
    );

    let no_dangling = r#"auth-decision failures:n previous:n current:n>t;diff=-current previous;>=failures 5 & <diff 3600 "locked";"allowed"
"#;
    let (ok2, json2) = check_json("infix_amp_tail", no_dangling);
    assert!(!ok2);
    let d2 = json2["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "ILO-T008")
        .unwrap_or_else(|| panic!("expected ILO-T008 on braceless guard: {json2}"));
    assert!(
        d2["suggestion"]
            .as_str()
            .unwrap()
            .contains("put `&` before BOTH conditions"),
        "expected prefix `&` hint on ILO-T008: {json2}"
    );
}

#[test]
fn nested_qh_in_then_branch_parses_and_missing_else_gives_clean_diagnostic() {
    // Missing outer else-branch (exact spark3 Exp J failure)
    let missing_else = r#"auth-decision failures:n previous:n current:n>t;?h >=failures 5 ?h >3600 -current previous "locked" "allowed"
"#;
    let (ok, json) = check_json("qh_missing_else", missing_else);
    assert!(!ok);
    let diags = json["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1, "expected single clean diagnostic: {json}");
    assert_eq!(diags[0]["code"], "ILO-P009");
    assert!(
        diags[0]["message"]
            .as_str()
            .unwrap()
            .contains("missing its else-branch"),
        "expected missing else-branch message: {json}"
    );
    let span_end = diags[0]["labels"][0]["end"].as_u64().unwrap_or(0);
    assert!(
        span_end > 0,
        "missing else-branch span should anchor to last token, not 0..0: {json}"
    );

    // Valid nested `?h` in then-branch + local `h` bool subject preserved
    let valid = r#"
auth-decision failures:n previous:n current:n>t
  ?h >=failures 5 ?h >3600 -current previous "locked" "allowed" "allowed"
bool-h flag:b>n
  h = flag
  ?h 10 20
main>t
  a = auth-decision 5 100 200
  b = auth-decision 5 100 3700
  c = auth-decision 2 100 200
  d = bool-h true
  e = bool-h false
  cat [a b c (str d) (str e)] "|"
"#;
    let (ok2, json2) = check_json("qh_nested_valid", valid);
    assert!(ok2, "expected nested ?h in then-branch to pass: {json2}");

    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("qh_nested_valid.@");
    std::fs::write(&path, valid).expect("write");
    let run = ilo().arg(&path).output().expect("run");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "locked|allowed|allowed|10|20"
    );
}

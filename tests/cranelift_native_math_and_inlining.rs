//! Cross-engine parity and edge-case tests for Cranelift native math IR,
//! basic-block flow-sensitive type tracking, fallthrough dominance, and
//! inlining across VM, Cranelift JIT, and Cranelift AOT.

#![cfg(feature = "cranelift")]

use std::process::Command;

use ilo::ast::Span;
use ilo::vm::NanVal;
use ilo::vm::jit_cranelift::{self, JIT_FALLBACK_TAG};

fn ilo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ilo"))
}

/// Compile and execute `entry` directly through `jit_cranelift::compile_and_call`
/// so tests fail hard if native JIT compilation ever returns `NotEligible` or panics.
fn assert_direct_jit_compiles_and_matches(tag: &str, src: &str, entry: &str, expected: &str) {
    let tokens: Vec<_> = ilo::lexer::lex(src)
        .unwrap_or_else(|e| panic!("{tag}: lex failed: {e:?}"))
        .into_iter()
        .map(|(t, r)| {
            (
                t,
                Span {
                    start: r.start,
                    end: r.end,
                },
            )
        })
        .collect();
    let (program, errs) = ilo::parser::parse(tokens);
    assert!(errs.is_empty(), "{tag}: parse failed: {errs:?}");
    let compiled =
        ilo::vm::compile(&program).unwrap_or_else(|e| panic!("{tag}: vm compile failed: {e:?}"));
    let idx = compiled
        .func_names
        .iter()
        .position(|n| n == entry)
        .unwrap_or_else(|| panic!("{tag}: entry {entry:?} not found"));
    let bits = jit_cranelift::compile_and_call(
        &compiled.chunks[idx],
        &compiled.nan_constants[idx],
        &[],
        &compiled,
    )
    .unwrap_or_else(|e| panic!("{tag}: direct Cranelift JIT compile_and_call failed: {e:?}"));
    let val = NanVal(bits).to_value();
    assert_eq!(
        val.to_string(),
        expected,
        "{tag}/direct-jit result mismatch"
    );
}

fn assert_all_engines_eq(tag: &str, src: &str, expected: &str) {
    assert_direct_jit_compiles_and_matches(tag, src, "main", expected);

    let dir = tempfile::TempDir::new().expect("create private temp dir");
    let src_path = dir.path().join(format!("{tag}.@"));
    let bin_path = dir.path().join(format!("{tag}.bin"));
    std::fs::write(&src_path, src).expect("write source");

    for engine in ["--vm", "--jit"] {
        let out = ilo()
            .arg(&src_path)
            .arg(engine)
            .output()
            .expect("run in-process");
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains(JIT_FALLBACK_TAG),
            "{tag}/{engine} fell back from JIT: stderr={stderr}"
        );
        assert!(
            out.status.success(),
            "{tag}/{engine} failed: stderr={stderr}"
        );
        assert_eq!(stdout, expected, "{tag}/{engine} mismatch");
    }

    let build = ilo()
        .args(["build"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("build AOT");
    assert!(
        build.status.success(),
        "{tag}/aot build failed: stderr={}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin_path).output().expect("run AOT");
    let aot_stdout = String::from_utf8_lossy(&run.stdout).trim().to_string();
    assert!(
        run.status.success(),
        "{tag}/aot run failed: stderr={}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(aot_stdout, expected, "{tag}/aot mismatch");
}

fn assert_vm_jit_fail_with(tag: &str, src: &str, needle: &str) {
    let dir = tempfile::TempDir::new().expect("create private temp dir");
    let src_path = dir.path().join(format!("{tag}.@"));
    std::fs::write(&src_path, src).expect("write source");

    for engine in ["--vm", "--jit"] {
        let out = ilo()
            .arg(&src_path)
            .arg(engine)
            .output()
            .expect("run in-process");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains(JIT_FALLBACK_TAG),
            "{tag}/{engine} fell back from JIT: stderr={stderr}"
        );
        let combined = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr);
        assert!(
            !out.status.success(),
            "{tag}/{engine} unexpectedly succeeded: {combined}"
        );
        assert!(
            combined.contains(needle),
            "{tag}/{engine} expected {needle:?} in {combined:?}"
        );
    }
}

#[test]
fn inline_math_ops_and_inlining_parity() {
    let src = r#"
sq x:n>n; * x x
half-floor x:n>n
  nv = - 0 x
  + (// (+ x 11) 2) (clamp nv -5 5)
main>n
  a = flr -2.3
  b = cel -2.3
  c = abs -7.5
  d = sqrt 16
  ev = min 9 -4
  f = max 9 -4
  g = clamp 12 0 10
  h = clamp -3 0 10
  k = sq 5
  m = half-floor 7
  + (+ (+ (+ a b) (+ c d)) (+ (+ ev f) (+ g h))) (+ k m)
"#;
    // a=-3, b=-2, c=7.5, d=4 => 6.5
    // ev=-4, f=9, g=10, h=0 => 15
    // k=25, m=floor(18/2)+clamp(-7,-5,5)=9-5=4 => 29
    // total = 6.5 + 15 + 29 = 50.5
    assert_all_engines_eq("math_inline", src, "50.5");
}

#[test]
fn inlined_helper_parameter_reassignment_updates_f64_shadow() {
    let src = r#"
bump-sq x:n>n
  x = + x 1
  * x x
main>n
  + (bump-sq 2) (bump-sq 4)
"#;
    // bump-sq(2) = 3*3 = 9; bump-sq(4) = 5*5 = 25 => 34
    assert_all_engines_eq("inline_param_reassign", src, "34");
}

#[test]
fn inline_mod_fast_slow_and_negative_zero_sign_parity() {
    let src = r#"
main>n
  a = mod 17 5
  b = mod -17 5
  c = mod 17 -5
  d = mod -17 -5
  fv = mod 5.5 2
  big = 9007199254740992
  gv = mod big 3
  negz = atan2 (mod -4 2) -1
  posz = atan2 (mod 4 2) -1
  sign-ok = ? (& (< negz 0) (> posz 0)) 1 0
  + (+ (+ (+ a b) (+ c d)) (+ fv gv)) sign-ok
"#;
    // a=2, b=-2, c=2, d=-2 => 0; fv=1.5; 2^53 % 3 = 2; sign-ok = 1 => 4.5
    assert_all_engines_eq("mod_paths", src, "4.5");
}

#[test]
fn mod_and_floordiv_by_zero_raise_runtime_errors() {
    assert_vm_jit_fail_with("mod_zero", "f x:n>n; mod x 0\nmain>n; f 7\n", "ILO-R004");
    assert_vm_jit_fail_with("fdiv_zero", "f x:n>n; // x 0\nmain>n; f 7\n", "ILO-R003");
}

#[test]
fn flow_typing_within_not_and_bool_return_soundness() {
    let src = r#"
in-band x:n lo:n hi:n>b
  within x lo hi
main>n
  acc = 0
  @i 0..20 {
    ok = & (in-band i 4 12) (! (== (mod i 3) 0))
    ok { acc = + acc i }
    extra = ? (within i 15 18) i 0
    acc = + acc extra
  }
  acc
"#;
    // i in 4..=12 not divisible by 3: 4+5+7+8+10+11 = 45
    // i in 15..=18: 15+16+17+18 = 66
    // total = 111
    assert_all_engines_eq("flow_within_bool", src, "111");
}

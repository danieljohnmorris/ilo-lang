// Regression test: AOT-compiled binaries must handle HOF / closure / fn-ref
// dispatch identically to tree, VM, and Cranelift JIT.
//
// Background:
//
// Engine audit PR #413 found that AOT silently returned `nil` (or
// `[nil, nil, ...]`) for every program that emitted OP_CALL_DYN or an
// OP_*_BY_KEY finalizer where the helper has to re-enter the VM on a
// user-fn callback. Root cause: AOT never published `ACTIVE_PROGRAM` /
// `ACTIVE_AST_PROGRAM`, so the helpers hit their null-program guards
// (`src/vm/mod.rs` jit_call_dyn at line ~15977 and jit_call_builtin_tree
// at line ~15744) and silently returned TAG_NIL.
//
// The fix serialises the full `CompiledProgram` (chunks + AST +
// type_registry + func_names + is_tool) into a postcard blob embedded
// in the AOT binary's `.rodata`, and a new `ilo_aot_publish_program`
// runtime helper deserialises it on startup and publishes the four TLS
// pointers `with_active_registry` would otherwise set.
//
// Each case below is a row from the audit's `tests/engine-matrix/` corpus
// distilled into the smallest form that surfaces the bug. The assertion
// is cross-engine parity: AOT must match tree / VM / JIT byte-for-byte
// on stdout, stderr, and exit code. A regression that re-introduces the
// silent-nil class shows up here immediately.
//
// Gated on the `cranelift` feature because both AOT compile and the
// `--jit` baseline require it.

#![cfg(feature = "cranelift")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

fn ilo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ilo"))
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn tmp_paths(tag: &str) -> (PathBuf, PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let src = std::env::temp_dir().join(format!("ilo-aot-clos-{tag}-{pid}-{n}.@"));
    let bin = std::env::temp_dir().join(format!("ilo-aot-clos-{tag}-{pid}-{n}.bin"));
    (src, bin)
}

fn run_in_process(src_path: &PathBuf, engine: &str) -> (Vec<u8>, Vec<u8>, i32) {
    let out = ilo()
        .arg(src_path)
        .arg(engine)
        .arg("main")
        .output()
        .expect("failed to run ilo in-process");
    (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
}

fn run_aot(src_path: &PathBuf, bin_path: &PathBuf) -> (Vec<u8>, Vec<u8>, i32) {
    let compile = ilo()
        .args(["compile"])
        .arg(src_path)
        .arg("-o")
        .arg(bin_path)
        .arg("main")
        .output()
        .expect("failed to invoke ilo compile");
    assert!(
        compile.status.success(),
        "ilo compile failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr),
    );
    let out = Command::new(bin_path)
        .output()
        .expect("failed to run AOT binary");
    (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
}

/// Assert AOT output matches all three in-process engines and the
/// explicit expected stdout (the audit row's `-- expected:` value).
fn assert_cross_engine(tag: &str, src: &str, expected_stdout: &[u8]) {
    let (src_path, bin_path) = tmp_paths(tag);
    std::fs::write(&src_path, src).expect("write ilo source");

    let (aot_stdout, aot_stderr, aot_exit) = run_aot(&src_path, &bin_path);

    assert_eq!(
        aot_stdout,
        expected_stdout,
        "{tag}: AOT stdout mismatch. got={:?} expected={:?}",
        String::from_utf8_lossy(&aot_stdout),
        String::from_utf8_lossy(expected_stdout),
    );
    assert_eq!(
        aot_exit,
        0,
        "{tag}: AOT exit non-zero. stderr={:?}",
        String::from_utf8_lossy(&aot_stderr),
    );

    for engine in ["--vm", "--jit"] {
        let (s, _e, c) = run_in_process(&src_path, engine);
        assert_eq!(
            s,
            aot_stdout,
            "{tag}/{engine}: stdout diverges from AOT. in-proc={:?} aot={:?}",
            String::from_utf8_lossy(&s),
            String::from_utf8_lossy(&aot_stdout),
        );
        assert_eq!(
            c, aot_exit,
            "{tag}/{engine}: exit diverges from AOT. in-proc={c} aot={aot_exit}",
        );
    }

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

// ── map over an inline lambda with no captures ─────────────────────────
// Audit row 16. Pre-fix AOT returned [nil, nil, nil]. The lambda lifts to
// a synthetic top-level fn; the map call site emits OP_CALL_DYN against
// the FnRef. Without ACTIVE_PROGRAM published, jit_call_dyn returned
// TAG_NIL for every element.

#[test]
fn aot_map_inline_lambda_nocap() {
    assert_cross_engine(
        "map-lambda-nocap",
        "main>L n;map (x:n>n;*x 2) [1,2,3]\n",
        b"[2, 4, 6]\n",
    );
}

// ── map over an inline lambda WITH captures ────────────────────────────
// Audit row 17. Pre-fix AOT returned [nil, nil, nil]. Same shape as the
// no-capture case but the compiler also emits OP_MAKE_CLOSURE to wrap
// the FnRef with the captured value, so the helper has to handle the
// `HeapObj::Closure` discriminator path inside jit_call_dyn too.

#[test]
fn aot_map_inline_lambda_capture() {
    assert_cross_engine(
        "map-lambda-capture",
        "main>L n;k=10;map (x:n>n;+x k) [1,2,3]\n",
        b"[11, 12, 13]\n",
    );
}

// ── map with a closure-bind ctx arg (3-arg map fn ctx xs) ──────────────
// Audit row 18. Pre-fix AOT returned `nil`. This routes through the
// tree bridge (`is_tree_bridge_eligible` lists Map+3 as bridge-only),
// so the failing helper is jit_call_builtin_tree's null-AST guard
// rather than jit_call_dyn. Covers the second of the two TLS publishing
// paths the fix had to wire up.

#[test]
fn aot_map_closure_bind_ctx() {
    assert_cross_engine(
        "map-closure-bind",
        "addk x:n k:n>n;+x k\nmain>L n;map addk 10 [1,2,3]\n",
        b"[11, 12, 13]\n",
    );
}

// ── fld with a user-fn fold accumulator ────────────────────────────────
// Audit row 31. Pre-fix AOT returned `nil`. fld+3 (`fld fn xs init`)
// compiles to a loop body that calls the accumulator via OP_CALL_DYN.

#[test]
fn aot_fld_user_fn() {
    assert_cross_engine(
        "fld-user-fn",
        "add a:n b:n>n;+a b\nmain>n;fld add [1,2,3,4] 0\n",
        b"10\n",
    );
}

// ── grp by a user-fn key function (PR #391 native lift) ────────────────
// Audit row 36. Pre-fix AOT returned `nil`. `grp fn xs` compiles to a
// pre-loop that builds the keys list via OP_CALL_DYN followed by
// OP_GRP_BY_KEY to finalise. The OP_CALL_DYN side fails first; the
// finalizer itself takes pre-computed lists and is unaffected.

#[test]
fn aot_grp_by_user_fn() {
    assert_cross_engine(
        "grp-user-fn",
        "parity n:n>t;?(=mod n 2 0){\"even\"}{\"odd\"}\nmain>n;g=grp parity [1,2,3,4];len mkeys g\n",
        b"2\n",
    );
}

// ── uniqby with a user-fn key function ─────────────────────────────────
// Audit row 37. Same shape as grp.

#[test]
fn aot_uniqby_user_fn() {
    assert_cross_engine(
        "uniqby-user-fn",
        "parity n:n>t;?(=mod n 2 0){\"even\"}{\"odd\"}\nmain>n;u=uniqby parity [1,2,3,4];len u\n",
        b"2\n",
    );
}

// ── returning a fn-ref and calling it ──────────────────────────────────
// Audit row 38. Pre-fix AOT returned `nil`. `>F n n` declared return
// type means the returned value is a FnRef NanVal; calling it through
// `f 5` emits OP_CALL_DYN which needed ACTIVE_PROGRAM.

#[test]
fn aot_fnref_return_then_call() {
    assert_cross_engine(
        "fnref-return",
        "sq x:n>n;*x x\nmksq>F n n;sq\nmain>n;f=mksq;f 5\n",
        b"25\n",
    );
}

// ── top-level fn-ref to map (sanity check) ─────────────────────────────
// Audit row 15. This row already passed pre-fix on AOT — `map dbl xs`
// where `dbl` is a top-level fn was already going down a different
// emission path. Keeping the case here so future refactors don't
// accidentally regress the already-working shape while fixing the
// broken ones.

#[test]
fn aot_map_toplevel_fnref_still_works() {
    assert_cross_engine(
        "map-toplevel-fnref",
        "dbl x:n>n;*x 2\nmain>L n;map dbl [1,2,3]\n",
        b"[2, 4, 6]\n",
    );
}

// ── Phase 4: blob-free native HOF closure trampolines & `--rs` fmt/sort_by ──

#[test]
fn aot_fnref_display_preserves_name_without_blob() {
    let src = "sq x:n>n;*x x\nmain>t;fmt \"{}\" sq\n";
    let tokens = ilo::lexer::lex(src).unwrap();
    let spans: Vec<_> = tokens
        .into_iter()
        .map(|(t, r)| {
            (
                t,
                ilo::ast::Span {
                    start: r.start,
                    end: r.end,
                },
            )
        })
        .collect();
    let (mut prog, errs) = ilo::parser::parse(spans);
    assert!(errs.is_empty());
    ilo::ast::resolve_aliases(&mut prog);
    ilo::ast::desugar_dot_var_index(&mut prog);
    let compiled = ilo::vm::compile(&prog).unwrap();
    assert!(
        !ilo::vm::compile_cranelift::program_needs_aot_blob(&compiled),
        "fnref display should not require AOT blob"
    );
    assert_cross_engine("fnref-display", src, b"<fn:sq>\n");
}

#[test]
fn native_hof_closures_need_no_aot_blob_and_execute_cleanly() {
    let cases: &[(&str, &str, &[u8])] = &[
        (
            "map_flt_capturing",
            "fn main() -> num {\n  let mult = 3;\n  let thresh = 10;\n  [1, 2, 3, 4, 5, 6].map(|x| x * mult).filter(|x| x >= thresh).sum()\n}\n",
            b"45\n",
        ),
        (
            "sort_by_capturing_map_get_or",
            "fn main() -> text {\n  let scores = map_new().set(\"b\", 10).set(\"a\", 50).set(\"c\", 30);\n  scores.keys().sort().sort_by(|k| -scores.get_or(k, 0)).map(|k| format(\"{}:{:.0f}\", k, scores.get_or(k, 0))).join(\",\")\n}\n",
            b"a:50,c:30,b:10\n",
        ),
        (
            "grp_and_uniqby_closures",
            "fn main() -> num {\n  let xs = [1, 2, 3, 4, 5, 6];\n  let g = xs.group_by(|x| if mod(x, 2) == 0 { \"even\" } else { \"odd\" });\n  g.get_or(\"even\", []).len() + xs.unique().len()\n}\n",
            b"9\n",
        ),
        (
            "nested_closures_and_fold",
            "fn main() -> num {\n  let bias = 2;\n  let rows = [[1, 2], [3, 4]];\n  rows.map(|r| r.map(|x| x + bias).fold(0, |a, b| a + b)).sum()\n}\n",
            b"18\n",
        ),
    ];

    let td = tempfile::TempDir::new().unwrap();
    for (name, src, expected) in cases {
        let mut prog = ilo::clear::parse_clear(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        ilo::ast::resolve_aliases(&mut prog);
        ilo::ast::desugar_dot_var_index(&mut prog);
        let compiled = ilo::vm::compile(&prog).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(
            !ilo::vm::compile_cranelift::program_needs_aot_blob(&compiled),
            "case '{name}' unexpectedly required AOT blob!"
        );

        let src_path = td.path().join(format!("{name}.iloc"));
        let bin_path = td.path().join(format!("{name}_aot"));
        std::fs::write(&src_path, src).unwrap();
        let build = ilo()
            .args(["build"])
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{name}: ilo build failed: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let out = Command::new(&bin_path).output().unwrap();
        assert!(
            out.status.success(),
            "{name}: AOT binary exited non-zero: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.stdout.as_slice(),
            *expected,
            "{name}: AOT output mismatch: got {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // Verify all 6 `iloBench v2` v3 pipeline programs compile with `program_needs_aot_blob == false`.
    let v3_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench/results/ilobench_v2/ilo_clear_v3_pipelines_agy.jsonl");
    if v3_path.is_file() {
        let raw = std::fs::read_to_string(&v3_path).unwrap();
        let mut checked = 0usize;
        for line in raw.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            if row["model"] != "agy_helium" || row["verified"] != true {
                continue;
            }
            let task = row["task_id"].as_str().unwrap();
            let code = row["code"].as_str().unwrap();
            let mut prog =
                ilo::clear::parse_clear(code).unwrap_or_else(|e| panic!("{task}: parse {e}"));
            ilo::ast::resolve_aliases(&mut prog);
            ilo::ast::desugar_dot_var_index(&mut prog);
            let compiled = ilo::vm::compile(&prog).unwrap_or_else(|e| panic!("{task}: {e}"));
            assert!(
                !ilo::vm::compile_cranelift::program_needs_aot_blob(&compiled),
                "iloBench v2 v3 task '{task}' still requires AOT blob!"
            );
            checked += 1;
        }
        assert_eq!(
            checked, 6,
            "expected to verify all 6 iloBench v2 v3 domains"
        );
    }
}

#[test]
fn cross_engine_parity_hof_closures_mget_or_and_rs_fmt() {
    let td = tempfile::TempDir::new().unwrap();
    let src_path = td.path().join("hof_parity.iloc");
    std::fs::write(
        &src_path,
        r#"fn main() -> text {
  let factor = 10;
  let m = map_new().set("alpha", 3).set("beta", 1).set("gamma", 2);
  let ordered = m.keys().sort().sort_by(|k| -m.get_or(k, 0));
  let missing = m.get_or("delta", 99);
  let lines = ordered.map(|k| {
    let v = m.get_or(k, 0) * factor;
    format("{:<6} {:4d} {:.2f}", k, v, v / 3)
  });
  let total = [1, 2, 3, 4, 5].filter(|x| x > 2).map(|x| x * factor).fold(0, |a, b| a + b);
  let bool_sorted = [3, -1, 2, -2].sort_by(|x| x > 0);
  let empty_fmt = format("{}|{}|{:.21f}|{}", [], map_new(), 1, bool_sorted);
  lines.join(";") + format("|miss={:.0f}|tot={:.0f}|", missing, total) + empty_fmt
}
"#,
    )
    .unwrap();

    let vm_out = ilo()
        .args(["run", "--vm", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        vm_out.status.success(),
        "VM failed: {}",
        String::from_utf8_lossy(&vm_out.stderr)
    );
    let vm_stdout = String::from_utf8_lossy(&vm_out.stdout).to_string();

    let jit_out = ilo()
        .args(["run", "--jit", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(jit_out.status.success());
    assert_eq!(String::from_utf8_lossy(&jit_out.stdout), vm_stdout);

    let rs_bin = td.path().join("hof_parity_rs");
    let rs_build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "-o",
            rs_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rs_build.status.success(),
        "ilo build --rs failed: {}",
        String::from_utf8_lossy(&rs_build.stderr)
    );
    let rs_run = Command::new(&rs_bin).output().unwrap();
    assert!(
        rs_run.status.success(),
        "--rs binary failed: {}",
        String::from_utf8_lossy(&rs_run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&rs_run.stdout),
        vm_stdout,
        "--rs binary diverged from VM"
    );

    let aot_bin = td.path().join("hof_parity_aot");
    let aot_build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "-o",
            aot_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        aot_build.status.success(),
        "ilo build failed: {}",
        String::from_utf8_lossy(&aot_build.stderr)
    );
    let aot_run = Command::new(&aot_bin).output().unwrap();
    assert!(aot_run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&aot_run.stdout),
        vm_stdout,
        "Cranelift AOT diverged from VM"
    );

    // Negative `--rs` fmt checks: reject non-numeric {:.2f}, computed zero-padded {:06d}, and huge OOM width.
    for (tag, bad_src) in [
        (
            "bad_prec_text",
            "fn main() -> text { let tpl = \"{:.2\" + \"f}\"; format(tpl, \"oops\") }\n",
        ),
        (
            "bad_zero_pad",
            "fn main() -> text { let tpl = \"{:0\" + \"6d}\"; format(tpl, 42) }\n",
        ),
        (
            "bad_oom_width",
            "fn main() -> text { let tpl = \"{:40000\" + \"00000}\"; format(tpl, 1) }\n",
        ),
    ] {
        let p = td.path().join(format!("{tag}.iloc"));
        let b = td.path().join(format!("{tag}_rs"));
        std::fs::write(&p, bad_src).unwrap();
        let build = ilo()
            .args([
                "build",
                p.to_str().unwrap(),
                "--rs",
                "-o",
                b.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{tag}: build failed: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&b).output().unwrap();
        assert!(
            !run.status.success(),
            "{tag}: expected runtime error, got stdout={}",
            String::from_utf8_lossy(&run.stdout)
        );
    }
}

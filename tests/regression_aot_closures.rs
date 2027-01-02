//! Cross-engine parity & zero-blob verification for Phase 4 native Cranelift
//! HOF closure lowering (`jit_call_dyn_native` + C-ABI trampolines) and `--rs` `fmt`.

use std::process::Command;

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

#[test]
fn native_hof_closures_need_no_aot_blob() {
    let cases: &[(&str, &str)] = &[
        (
            "map_flt_capturing",
            "fn main() -> num {\n  let mult = 3;\n  let thresh = 10;\n  [1, 2, 3, 4, 5, 6].map(|x| x * mult).filter(|x| x >= thresh).sum()\n}\n",
        ),
        (
            "sort_by_capturing_map_get_or",
            "fn main() -> text {\n  let scores = map_new().set(\"b\", 10).set(\"a\", 50).set(\"c\", 30);\n  scores.keys().sort().sort_by(|k| -scores.get_or(k, 0)).map(|k| format(\"{}:{:.0f}\", k, scores.get_or(k, 0))).join(\",\")\n}\n",
        ),
        (
            "grp_and_uniqby_closures",
            "fn main() -> num {\n  let xs = [1, 2, 3, 4, 5, 6];\n  let g = xs.group_by(|x| if mod(x, 2) == 0 { \"even\" } else { \"odd\" });\n  g.get_or(\"even\", []).len() + xs.unique().len()\n}\n",
        ),
        (
            "nested_closures_and_fold",
            "fn main() -> num {\n  let bias = 2;\n  let rows = [[1, 2], [3, 4]];\n  rows.map(|r| r.map(|x| x + bias).fold(0, |a, b| a + b)).sum()\n}\n",
        ),
    ];

    for (name, src) in cases {
        let mut prog = ilo::clear::parse_clear(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        ilo::ast::resolve_aliases(&mut prog);
        ilo::ast::desugar_dot_var_index(&mut prog);
        let compiled = ilo::vm::compile(&prog).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(
            !ilo::vm::compile_cranelift::program_needs_aot_blob(&compiled),
            "case '{name}' unexpectedly required AOT blob!"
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
  lines.join(";") + format("|miss={:.0f}|tot={:.0f}", missing, total)
}
"#,
    )
    .unwrap();

    // 1. VM run
    let vm_out = Command::new(ilo_bin())
        .args(["run", "--vm", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        vm_out.status.success(),
        "VM failed: {}",
        String::from_utf8_lossy(&vm_out.stderr)
    );
    let vm_stdout = String::from_utf8_lossy(&vm_out.stdout).to_string();

    // 2. JIT run
    let jit_out = Command::new(ilo_bin())
        .args(["run", "--jit", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        jit_out.status.success(),
        "JIT failed: {}",
        String::from_utf8_lossy(&jit_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&jit_out.stdout),
        vm_stdout,
        "JIT diverged from VM"
    );

    // 3. Rust backend (`ilo build --rs`)
    let rs_bin = td.path().join("hof_parity_rs");
    let rs_build = Command::new(ilo_bin())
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

    // 4. Cranelift AOT (`ilo build`, zero rustc)
    let aot_bin = td.path().join("hof_parity_aot");
    let aot_build = Command::new(ilo_bin())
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
        "ilo build (Cranelift AOT) failed: {}",
        String::from_utf8_lossy(&aot_build.stderr)
    );
    let aot_run = Command::new(&aot_bin).output().unwrap();
    assert!(
        aot_run.status.success(),
        "Cranelift AOT binary failed: {}",
        String::from_utf8_lossy(&aot_run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&aot_run.stdout),
        vm_stdout,
        "Cranelift AOT binary diverged from VM"
    );
}

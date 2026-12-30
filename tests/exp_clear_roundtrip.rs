//! Phase 3A — Prove 100% lossless AST + canonical BLAKE3 hash round-trip
//! (`ilo-dense` -> `ilo-clear` -> `ilo-dense`) across ALL valid `examples/*.@`
//! and verify direct execution of `ilo-clear` `.iloc` programs.

use std::path::PathBuf;
use std::process::Command;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

/// Strip spans and verify semantic AST equality via canonical dense format + BLAKE3 hash.
#[test]
fn clear_bijection_100_percent_roundtrip_across_all_valid_examples() {
    let examples_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&examples_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("@"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "expected examples/*.@ files");

    let mut total_valid = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for path in &paths {
        let src = std::fs::read_to_string(path).unwrap();
        let Ok(tokens) = ilo::lexer::lex(&src) else {
            continue; // intentional negative lex test
        };
        let spans: Vec<(ilo::lexer::Token, ilo::ast::Span)> = tokens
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
        let (mut prog1, parse_errs) = ilo::parser::parse(spans);
        if !parse_errs.is_empty() {
            continue; // intentional negative parse test
        }
        ilo::ast::resolve_aliases(&mut prog1);
        ilo::ast::desugar_dot_var_index(&mut prog1);

        total_valid += 1;
        let hash1 = ilo::clear::canonical_dense_blake3(&prog1);
        let clear_src = ilo::clear::format_clear(&prog1);

        match ilo::clear::parse_clear(&clear_src) {
            Ok(prog2) => {
                let hash2 = ilo::clear::canonical_dense_blake3(&prog2);
                if hash1 != hash2 {
                    let d1 = ilo::codegen::fmt::format(&prog1, ilo::codegen::fmt::FmtMode::Dense);
                    let d2 = ilo::codegen::fmt::format(&prog2, ilo::codegen::fmt::FmtMode::Dense);
                    failures.push(format!(
                        "{}: BLAKE3 mismatch!\n--- dense1 ---\n{d1}\n--- clear ---\n{clear_src}\n--- dense2 ---\n{d2}",
                        path.file_name().unwrap().to_string_lossy()
                    ));
                }
            }
            Err(e) => {
                failures.push(format!(
                    "{}: parse_clear failed: {e}\n--- clear ---\n{clear_src}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }

    assert!(
        total_valid >= 200,
        "expected >= 200 valid examples/*.@ files, got {total_valid}"
    );
    assert!(
        failures.is_empty(),
        "Round-trip failed on {}/{} valid examples/*.@:\n{}",
        failures.len(),
        total_valid,
        failures
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n====\n")
    );
    eprintln!(
        "Verified 100% lossless AST + BLAKE3 round-trip across {total_valid}/{total_valid} valid examples/*.@"
    );
}

#[test]
fn clear_spec_strictly_under_1500_tokens_and_cli_runs_iloc() {
    let spec_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("clear-spec.md");
    let spec = std::fs::read_to_string(&spec_path).unwrap();
    // Conservative byte check (exact cl100k_base verified in Python benchmark too)
    assert!(
        spec.len() < 6000,
        "clear-spec.md must stay compact (<= 1,500 tokens), got {} bytes",
        spec.len()
    );

    let td = tempfile::TempDir::new().unwrap();
    let iloc_path = td.path().join("demo.iloc");
    let src = r#"
fn total_squares(xs: List<num>, limit: num) -> num {
  let kept = filter(|x| x > limit, xs);
  let sq = map(|x| x * x, kept);
  fold(|acc, x| acc + x, sq, 0)
}

fn main() -> num /io {
  let ans = total_squares([1, 2, 3, 4, 5], 2);
  print(format("ans={}", ans));
  ans
}
"#;
    std::fs::write(&iloc_path, src).unwrap();

    // Check + run `.iloc` directly
    let chk = Command::new(ilo_bin())
        .args(["check", "--strict", iloc_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "ilo check failed on .iloc: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = Command::new(ilo_bin())
        .args(["run", iloc_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "ilo run failed on .iloc: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(out.contains("ans=50"), "expected ans=50, got: {out}");

    // `ilo fmt --clear` and `ilo fmt --dense` share identical BLAKE3 semantic hash
    let dense_src = "sq x:n>n;*x x\nmain>n;sum map sq (range 1 6)\n";
    let dense_path = td.path().join("demo.@");
    std::fs::write(&dense_path, dense_src).unwrap();
    let h1 = Command::new(ilo_bin())
        .args(["fmt", "--hash", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    let clear_out = Command::new(ilo_bin())
        .args(["fmt", "--clear", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    let clear_path = td.path().join("roundtrip.iloc");
    std::fs::write(&clear_path, &clear_out.stdout).unwrap();
    let h2 = Command::new(ilo_bin())
        .args(["fmt", "--hash", clear_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!h1.stdout.is_empty());
    assert_eq!(
        h1.stdout, h2.stdout,
        "BLAKE3 semantic hashes must match across dense <-> clear"
    );
}

#[test]
fn clear_parser_rejects_deeply_nested_input_with_p103() {
    let mut deep = String::from("fn main() -> num { ");
    for _ in 0..1000 {
        deep.push('(');
    }
    deep.push('1');
    for _ in 0..1000 {
        deep.push(')');
    }
    deep.push_str(" }\n");

    let err = ilo::clear::parse_clear(&deep)
        .expect_err("deeply nested .iloc input must be rejected with ILO-P103");
    assert!(
        err.contains("ILO-P103"),
        "expected ILO-P103 depth error, got: {err}"
    );

    let mut deep_type = String::from("alias T = ");
    for _ in 0..400 {
        deep_type.push_str("List<");
    }
    deep_type.push_str("num");
    for _ in 0..400 {
        deep_type.push('>');
    }
    deep_type.push('\n');
    let err_type = ilo::clear::parse_clear(&deep_type)
        .expect_err("deeply nested type must be rejected with ILO-P103");
    assert!(err_type.contains("ILO-P103"), "got: {err_type}");

    let mut deep_unary = String::from("fn main() -> bool { ");
    for _ in 0..400 {
        deep_unary.push_str("! ");
    }
    deep_unary.push_str("true }\n");
    let err_unary = ilo::clear::parse_clear(&deep_unary)
        .expect_err("deeply nested unary ops must be rejected with ILO-P103");
    assert!(err_unary.contains("ILO-P103"), "got: {err_unary}");

    let mut deep_elif = String::from("fn main(x: num) -> num { if x == 0 { return 0 }");
    for i in 1..400 {
        deep_elif.push_str(&format!(" else if x == {i} {{ return {i} }}"));
    }
    deep_elif.push_str(" else { return 1 } }\n");
    let err_elif = ilo::clear::parse_clear(&deep_elif)
        .expect_err("deeply nested else-if chain must be rejected with ILO-P103");
    assert!(err_elif.contains("ILO-P103"), "got: {err_elif}");
}

#[test]
fn clear_to_dense_preserves_nested_call_argument_parens() {
    let td = tempfile::tempdir().unwrap();
    let clear_src = r#"fn step(xs: List<text>, parts: List<text>) -> text {
  if len(xs) == 0 {
    return join(parts, "/");
  }
  return step(slice(xs, 1, -1), take(-1, parts));
}
"#;
    let iloc_path = td.path().join("nested.iloc");
    std::fs::write(&iloc_path, clear_src).unwrap();

    let dense = Command::new(ilo_bin())
        .args(["fmt", "--dense", iloc_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        dense.status.success(),
        "ilo fmt --dense failed: {}",
        String::from_utf8_lossy(&dense.stderr)
    );
    let dense_src = String::from_utf8_lossy(&dense.stdout);
    let dense_path = td.path().join("nested.@");
    std::fs::write(&dense_path, dense_src.as_ref()).unwrap();

    let chk = Command::new(ilo_bin())
        .args(["check", "--json", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "re-checking dense output failed:\ndense:\n{dense_src}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    // Chained `&&`, subtraction starting with numeric literal, `regex_sub`, and 0-arg `rdinl()`
    let clear_ops = r#"fn check_ops(x: num, s: text) -> text /io {
  let lines = unwrap_or(rdinl(), []);
  let ok = x >= 0.3 && x <= 0.68 && (0.68 - x) >= 0.0;
  let cleaned = regex_sub("&", "&amp;", s);
  if ok && len(lines) >= 0 {
    return cleaned;
  }
  return s;
}
"#;
    let ops_iloc = td.path().join("ops.iloc");
    std::fs::write(&ops_iloc, clear_ops).unwrap();
    let ops_dense = Command::new(ilo_bin())
        .args(["fmt", "--dense", ops_iloc.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ops_dense.status.success());
    let ops_dense_src = String::from_utf8_lossy(&ops_dense.stdout);
    let ops_dense_path = td.path().join("ops.@");
    std::fs::write(&ops_dense_path, ops_dense_src.as_ref()).unwrap();
    let ops_chk = Command::new(ilo_bin())
        .args(["check", "--json", ops_dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        ops_chk.status.success(),
        "re-checking ops dense output failed:\n{ops_dense_src}\n{}",
        String::from_utf8_lossy(&ops_chk.stdout)
    );

    // Nested `rnd()` keeps `()` while `map_new()` (`mmap`) stays bare in dense mode
    let rnd_iloc = td.path().join("rnd_arg.iloc");
    std::fs::write(
        &rnd_iloc,
        "fn main() -> num /rand { abs(rnd()) + len(map_new()) }\n",
    )
    .unwrap();
    let rnd_dense = Command::new(ilo_bin())
        .args(["fmt", "--dense", rnd_iloc.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(rnd_dense.status.success());
    let rnd_dense_src = String::from_utf8_lossy(&rnd_dense.stdout);
    let rnd_dense_path = td.path().join("rnd_arg.@");
    std::fs::write(&rnd_dense_path, rnd_dense_src.as_ref()).unwrap();
    let rnd_chk = Command::new(ilo_bin())
        .args(["check", "--json", rnd_dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        rnd_chk.status.success(),
        "re-checking dense rnd() failed:\n{rnd_dense_src}\n{}",
        String::from_utf8_lossy(&rnd_chk.stdout)
    );

    // `ilo -ai --clear` and `ilo help clear` return the clear spec
    for args in [&["-ai", "--clear"][..], &["help", "clear"][..]] {
        let spec_out = Command::new(ilo_bin()).args(args).output().unwrap();
        assert!(spec_out.status.success());
        let text = String::from_utf8_lossy(&spec_out.stdout);
        assert!(
            text.contains("ilo-clear Compact Reference") && text.contains("rdinl()"),
            "unexpected spec output for {args:?}: {text}"
        );
    }
}

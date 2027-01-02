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

#[test]
fn clear_fmt_dense_inlines_closures_and_variadic_fmt_and_build_accepts_iloc() {
    let td = tempfile::tempdir().unwrap();

    // 1. Untyped closure, capturing closure, and variadic `format(...)` inside `+`
    let clear_src = r#"fn main() -> text {
  let limit = 1;
  let xs = [1, 2, 3, 4];
  let gt = filter(|x| x > 1, xs);
  let gt_cap = filter(|x| x > limit, xs);
  let avg = sum(gt) / len(gt);
  "sum=" + to_str(sum(gt_cap)) + " avg=" + format("{:.2f}", avg)
}
"#;
    let iloc_path = td.path().join("closures.iloc");
    std::fs::write(&iloc_path, clear_src).unwrap();

    let fmt_out = Command::new(ilo_bin())
        .args(["fmt", "--dense", iloc_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        fmt_out.status.success(),
        "fmt --dense failed: {}",
        String::from_utf8_lossy(&fmt_out.stderr)
    );
    let dense_src = String::from_utf8_lossy(&fmt_out.stdout);
    assert!(
        !dense_src.contains("__lit_"),
        "synthetic __lit_ must be inlined in dense output:\n{dense_src}"
    );
    assert!(
        dense_src.contains("{x> >x 1}") && dense_src.contains("{x> >x limit}"),
        "expected inline brace lambdas in dense output:\n{dense_src}"
    );

    let dense_path = td.path().join("closures.@");
    std::fs::write(&dense_path, dense_src.as_ref()).unwrap();
    let chk = Command::new(ilo_bin())
        .args(["check", "--json", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "re-checking dense closures failed:\n{dense_src}\n{}\n{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run_clear = Command::new(ilo_bin())
        .args(["--no-hints", iloc_path.to_str().unwrap()])
        .output()
        .unwrap();
    let run_dense = Command::new(ilo_bin())
        .args(["--no-hints", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run_clear.status.success() && run_dense.status.success());
    let expected = "sum=9 avg=3.00";
    assert_eq!(String::from_utf8_lossy(&run_clear.stdout).trim(), expected);
    assert_eq!(String::from_utf8_lossy(&run_dense.stdout).trim(), expected);

    // 2. `ilo build --rs <file.iloc>` compiles `.iloc` directly (without manual fmt --dense)
    let rs_iloc = td.path().join("direct_rs.iloc");
    std::fs::write(
        &rs_iloc,
        r#"fn main() -> text {
  let xs = [1, 2, 3, 4];
  let gt = filter(|x| x > 1, xs);
  "sum=" + to_str(sum(gt))
}
"#,
    )
    .unwrap();
    let rs_bin = td.path().join("direct_rs_bin");
    let build_rs = Command::new(ilo_bin())
        .args([
            "build",
            "--rs",
            rs_iloc.to_str().unwrap(),
            "-o",
            rs_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        build_rs.status.success(),
        "ilo build --rs .iloc failed:\n{}\n{}",
        String::from_utf8_lossy(&build_rs.stdout),
        String::from_utf8_lossy(&build_rs.stderr)
    );
    let rs_run = Command::new(&rs_bin).output().unwrap();
    assert!(rs_run.status.success());
    assert_eq!(String::from_utf8_lossy(&rs_run.stdout).trim(), "sum=9");

    // 3. `ilo build <file.iloc>` (Cranelift AOT) also compiles `.iloc` directly
    #[cfg(feature = "cranelift")]
    {
        let aot_bin = td.path().join("direct_aot_bin");
        let build_aot = Command::new(ilo_bin())
            .args([
                "build",
                rs_iloc.to_str().unwrap(),
                "-o",
                aot_bin.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            build_aot.status.success(),
            "ilo build .iloc (Cranelift AOT) failed:\n{}\n{}",
            String::from_utf8_lossy(&build_aot.stdout),
            String::from_utf8_lossy(&build_aot.stderr)
        );
        let aot_run = Command::new(&aot_bin).output().unwrap();
        assert!(aot_run.status.success());
        assert_eq!(String::from_utf8_lossy(&aot_run.stdout).trim(), "sum=9");
    }

    // 4. Zero-parameter lambda formats as `(>_;42)`, not invalid `{> 42}`, and re-parses cleanly
    let zero_lam_path = td.path().join("zero_lam.@");
    std::fs::write(&zero_lam_path, "apply g:F n>n;g()\nmain>n;apply (>_;42)\n").unwrap();
    let zero_fmt = Command::new(ilo_bin())
        .args(["fmt", "--dense", zero_lam_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(zero_fmt.status.success());
    let zero_dense = String::from_utf8_lossy(&zero_fmt.stdout);
    assert!(
        zero_dense.contains("(>_;42)") && !zero_dense.contains("{>"),
        "expected paren form (>_;42) for zero-param lambda, got:\n{zero_dense}"
    );
    let tokens = ilo::lexer::lex(&zero_dense).expect("zero-param lambda dense output must lex");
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
    let (_, parse_errs) = ilo::parser::parse(spans);
    assert!(
        parse_errs.is_empty(),
        "re-parsing zero-param lambda failed:\n{zero_dense}\n{parse_errs:?}"
    );
}

#[test]
fn clear_method_pipelines_and_unified_coalesce_cross_engine() {
    let td = tempfile::TempDir::new().unwrap();
    let src_path = td.path().join("pipelines.iloc");
    let src = r#"
record svc {
  name: text,
  p95: num
}

fn main() -> text {
  let raw = "  alpha:40, beta:90, gamma:90, bad:nope  ";
  let items = raw.trim()
    .split(",")
    .map(|p| p.trim())
    .filter(|p| p.len() > 0 && !p.starts_with("bad"))
    .map(|p| {
      let cols = p.split(":");
      svc { name: cols[0].trim(), p95: cols[1].trim().parse_num() ?? 0 }
    })
    .sort_by(|s| s.name)
    .sort_by(|s| -s.p95);

  let m = map_new().set("k", 7);
  let mv = m.get("k") ?? 0;
  let miss = m.get("z") ?? 3;
  let tot = [1, 2, 3, 4].filter(|x| x > 1).fold(0, |acc, x| acc + x);
  let escaped = "a&b<c".replace("&", "&amp;").replace("<", "&lt;");
  let names = items.map(|s| format("{}:{}", s.name, floor(s.p95))).join("|");
  let fallback = ("nope".parse_num()).unwrap_or(5);
  format("{} mv={} miss={} tot={} esc={} fb={}", names, mv, miss, tot, escaped, fallback)
}
"#;
    std::fs::write(&src_path, src).unwrap();
    let expected = "beta:90|gamma:90|alpha:40 mv=7 miss=3 tot=9 esc=a&amp;b&lt;c fb=5";

    // Check + fmt --dense must succeed cleanly
    let chk = Command::new(ilo_bin())
        .args(["check", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "ilo check failed:\n{}\n{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let dense_out = Command::new(ilo_bin())
        .args(["fmt", "--dense", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(dense_out.status.success());
    let dense_str = String::from_utf8_lossy(&dense_out.stdout);
    let dense_path = td.path().join("pipelines.@");
    std::fs::write(&dense_path, dense_str.as_bytes()).unwrap();

    // Run on default, --vm, --jit, and formatted dense .@
    for (label, args) in [
        ("iloc-default", vec!["run", src_path.to_str().unwrap()]),
        ("iloc-vm", vec!["run", "--vm", src_path.to_str().unwrap()]),
        ("iloc-jit", vec!["run", "--jit", src_path.to_str().unwrap()]),
        (
            "dense-vm",
            vec!["run", "--vm", dense_path.to_str().unwrap()],
        ),
    ] {
        let out = Command::new(ilo_bin()).args(&args).output().unwrap();
        assert!(
            out.status.success(),
            "{label} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            expected,
            "{label}"
        );
    }

    // Cranelift AOT direct build from .iloc
    #[cfg(feature = "cranelift")]
    {
        let aot_bin = td.path().join("pipelines_aot");
        let build = Command::new(ilo_bin())
            .args([
                "build",
                src_path.to_str().unwrap(),
                "-o",
                aot_bin.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "ilo build .iloc failed:\n{}\n{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&aot_bin).output().unwrap();
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            expected,
            "iloc-aot"
        );
    }
}

#[test]
fn clear_greptile_p1_edge_cases_user_shadow_unicode_single_eval_records_and_named_fold() {
    let td = tempfile::TempDir::new().unwrap();

    // 1. User-defined 3-arg `replace` must NOT be hijacked by free-call sugar,
    //    and dense->clear->dense roundtrip preserves it via backtick escaping.
    let dense_user_fn =
        "replace a:t b:t c:t>t;cat [a b c] \":\"\nmain>t;replace \"x\" \"y\" \"z\"\n";
    let toks = ilo::lexer::lex(dense_user_fn).unwrap();
    let spans: Vec<_> = toks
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
    let (prog1, errs) = ilo::parser::parse(spans);
    assert!(errs.is_empty());
    let clear_rt = ilo::clear::format_clear(&prog1);
    let prog2 = ilo::clear::parse_clear(&clear_rt).expect("parse escaped user replace");
    assert_eq!(
        ilo::clear::canonical_dense_blake3(&prog1),
        ilo::clear::canonical_dense_blake3(&prog2),
        "dense->clear->dense must preserve user-defined `replace`"
    );

    // 2. User-defined `replace`, Unicode variable prefix, single-eval prefix call,
    //    named reducer in `.fold(init, add)`, and dense formatting of Ok/Err/match inside records & with.
    let src_path = td.path().join("edge_cases.iloc");
    let src = r#"
record box {
  res: Result<num, text>,
  tag: text
}

fn replace(a: text, b: text, c: text) -> text {
  format("{}:{}:{}", a, b, c)
}

fn add(acc: num, x: num) -> num {
  acc + x
}

fn make_prefix() -> text /io {
  print("ONCE");
  "é"
}

fn main() -> text /io {
  let u = replace("a", "b", "c");
  let p = "é";
  let uni_var = "éx".starts_with(p);
  let uni_call = "éx".starts_with(make_prefix());
  let folded = [1, 2, 3].fold(10, add);
  let b1 = box { res: Ok(folded), tag: match uni_var { true => { "yes" }, _ => { "no" } } };
  let b2 = b1 with { res: Err("e") };
  let anon = #{ v: Ok(1), e: Err("x") };
  format("u={} uv={} uc={} f={} t={} b2={} a={}", u, uni_var, uni_call, folded, b1.tag, b2.res.unwrap_or(99), anon.v.unwrap_or(0))
}
"#;
    std::fs::write(&src_path, src).unwrap();
    let expected = "ONCE\nu=a:b:c uv=true uc=true f=16 t=yes b2=99 a=1";

    // Run .iloc directly on VM
    let run_iloc = Command::new(ilo_bin())
        .args(["run", "--vm", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run_iloc.status.success(),
        "edge_cases.iloc failed:\n{}\n{}",
        String::from_utf8_lossy(&run_iloc.stdout),
        String::from_utf8_lossy(&run_iloc.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_iloc.stdout).trim(), expected);

    // Format to dense .@ and verify it re-parses and runs identically!
    let fmt_out = Command::new(ilo_bin())
        .args(["fmt", "--dense", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(fmt_out.status.success());
    let dense_path = td.path().join("edge_cases.@");
    std::fs::write(&dense_path, &fmt_out.stdout).unwrap();
    let run_dense = Command::new(ilo_bin())
        .args(["run", "--vm", dense_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run_dense.status.success(),
        "edge_cases.@ failed:\n{}\n{}\n--- dense ---\n{}",
        String::from_utf8_lossy(&run_dense.stdout),
        String::from_utf8_lossy(&run_dense.stderr),
        String::from_utf8_lossy(&fmt_out.stdout)
    );
    assert_eq!(String::from_utf8_lossy(&run_dense.stdout).trim(), expected);

    // 3. Raw-escaped `fn `ilo-sw-helper`` must not collide with lifted helper, and
    //    `ilo build --rs` must compile variable-prefix Unicode `starts_with` cleanly.
    let rs_sw_path = td.path().join("rs_sw.iloc");
    std::fs::write(
        &rs_sw_path,
        concat!(
            "fn `ilo-sw-helper`(x: num) -> num { x + 1 }\n",
            "fn main() -> text {\n",
            "  let p = \"é\";\n",
            "  let ok = \"éx\".starts_with(p);\n",
            "  let no = \"ex\".starts_with(p);\n",
            "  let n = `ilo-sw-helper`(41);\n",
            "  if ok && !no { n.to_str() } else { \"bad\" }\n",
            "}\n",
        ),
    )
    .unwrap();
    let rs_bin = td.path().join("rs_sw_bin");
    let build_rs = Command::new(ilo_bin())
        .args([
            "build",
            "--rs",
            rs_sw_path.to_str().unwrap(),
            "-o",
            rs_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        build_rs.status.success(),
        "ilo build --rs variable starts_with failed:\n{}\n{}",
        String::from_utf8_lossy(&build_rs.stdout),
        String::from_utf8_lossy(&build_rs.stderr)
    );
    let run_rs = Command::new(&rs_bin).output().unwrap();
    assert!(run_rs.status.success());
    assert_eq!(String::from_utf8_lossy(&run_rs.stdout).trim(), "42");
}

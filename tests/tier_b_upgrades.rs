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

#[test]
fn ilo_fix_json_respects_compact_and_no_compact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clean.@");
    std::fs::write(&path, "main>n;42\n").unwrap();

    let out_compact = Command::new(ilo_bin())
        .args(["fix", path.to_str().unwrap(), "--json", "--compact"])
        .output()
        .unwrap();
    assert!(out_compact.status.success());
    let stdout_compact = String::from_utf8_lossy(&out_compact.stdout);
    assert_eq!(
        stdout_compact.lines().count(),
        1,
        "expected single-line compact JSON:\n{stdout_compact}"
    );
    let json_compact: serde_json::Value = serde_json::from_str(&stdout_compact).unwrap();
    assert_eq!(json_compact["schemaVersion"], 1);
    assert_eq!(json_compact["fixesApplied"], 0);

    let out_full = Command::new(ilo_bin())
        .args(["fix", path.to_str().unwrap(), "--json", "--no-compact"])
        .output()
        .unwrap();
    assert!(out_full.status.success());
    let stdout_full = String::from_utf8_lossy(&out_full.stdout);
    assert!(
        stdout_full.lines().count() > 1,
        "expected pretty-printed JSON with --no-compact:\n{stdout_full}"
    );
    let json_full: serde_json::Value = serde_json::from_str(&stdout_full).unwrap();
    assert_eq!(json_full["schemaVersion"], 1);
}

#[test]
fn effect_mocks_are_deterministic_and_strictly_scoped() {
    use ilo::effect_mock::{self, EffectMocks};

    assert!(!effect_mock::is_active());
    assert!(effect_mock::fs_read("/virtual/a.txt").is_none());

    {
        let mocks = EffectMocks::new()
            .with_fs("/virtual/a.txt", "hello-mock")
            .with_http("https://example.test/data", "{\"ok\":true}")
            .with_time_ms(1_700_000_000_000)
            .with_rand_seq([0.25, 0.75]);
        let _guard = effect_mock::enter_effect_mocks(mocks);

        assert!(effect_mock::is_active());
        assert_eq!(
            effect_mock::fs_read("/virtual/a.txt").as_deref(),
            Some("hello-mock")
        );
        assert!(effect_mock::fs_write(
            "/virtual/b.txt",
            "written".to_string()
        ));
        assert_eq!(
            effect_mock::fs_read("/virtual/b.txt").as_deref(),
            Some("written")
        );
        assert_eq!(
            effect_mock::http_get("https://example.test/data").as_deref(),
            Some("{\"ok\":true}")
        );
        assert_eq!(effect_mock::time_now_ms(), Some(1_700_000_000_000));
        assert_eq!(effect_mock::rand_next(), Some(0.25));
        assert_eq!(effect_mock::rand_next(), Some(0.75));
        assert_eq!(effect_mock::rand_next(), None);
        assert!(effect_mock::http_get("https://unmocked.test").is_none());
    }

    // RAII guard dropped: mocks must be completely gone.
    assert!(!effect_mock::is_active());
    assert!(effect_mock::fs_read("/virtual/a.txt").is_none());
    assert!(!effect_mock::fs_write("/virtual/c.txt", "nope".to_string()));
    assert!(effect_mock::time_now_ms().is_none());
    assert!(effect_mock::rand_next().is_none());
}

#[test]
fn interpreter_builtins_use_effect_mocks_and_fail_closed_when_unmocked() {
    use ilo::caps::{Caps, Policy};
    use ilo::effect_mock::{self, EffectMocks};
    use ilo::interpreter::{self, Value};
    use std::sync::Arc;

    let sandbox = Arc::new(Caps::Sandbox {
        net: Policy::List(vec![]),
        read: Policy::List(vec![]),
        write: Policy::List(vec![]),
        run: Policy::List(vec![]),
        env: Policy::List(vec![]),
        io: Policy::List(vec![]),
    });

    let parse = |src: &str| {
        let tokens = ilo::lexer::lex(src).unwrap();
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
        let (mut p, errs) = ilo::parser::parse(spans);
        assert!(errs.is_empty(), "parse errors: {errs:?}");
        ilo::ast::resolve_aliases(&mut p);
        p
    };

    let mocks = EffectMocks::new()
        .with_fs("/mem/in.txt", "mock-file-body")
        .with_http("https://mock.test/ok", "mock-http-body")
        .with_time_ms(1_700_000_000_000)
        .with_rand_seq([0.5]);
    let _guard = effect_mock::enter_effect_mocks(mocks);

    // 1. Mocked /time
    let p_time = parse("main>n;now-ms");
    assert_eq!(
        interpreter::run_with_caps(&p_time, Some("main"), vec![], sandbox.clone()).unwrap(),
        Value::Number(1_700_000_000_000.0)
    );

    // 2. Mocked /rand
    let p_rnd = parse("main>n;rnd");
    assert_eq!(
        interpreter::run_with_caps(&p_rnd, Some("main"), vec![], sandbox.clone()).unwrap(),
        Value::Number(0.5)
    );

    // 3. Mocked /fs read succeeds even under deny-all sandbox
    let p_rd = parse("main>R t t;rd \"/mem/in.txt\"");
    match interpreter::run_with_caps(&p_rd, Some("main"), vec![], sandbox.clone()).unwrap() {
        Value::Ok(inner) => assert_eq!(inner.to_string(), "mock-file-body"),
        other => panic!("expected Ok(mock-file-body), got {other:?}"),
    }

    // 4. Unmocked /fs read fails closed under deny-all sandbox
    let p_rd_unmocked = parse("main>R t t;rd \"/etc/passwd\"");
    match interpreter::run_with_caps(&p_rd_unmocked, Some("main"), vec![], sandbox.clone()).unwrap()
    {
        Value::Err(_) => {}
        other => panic!("expected Err under sandbox for unmocked path, got {other:?}"),
    }

    // 5. Mocked /http get succeeds even under deny-all sandbox
    let p_http = parse("main>R t t;get \"https://mock.test/ok\"");
    match interpreter::run_with_caps(&p_http, Some("main"), vec![], sandbox.clone()).unwrap() {
        Value::Ok(inner) => assert_eq!(inner.to_string(), "mock-http-body"),
        other => panic!("expected Ok(mock-http-body), got {other:?}"),
    }
}

#[test]
fn prnt_u32_le_writes_raw_little_endian_bytes_to_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.@");
    std::fs::write(&path, "main>n;prnt-u32-le [0 16711680]\n").unwrap();

    let out = Command::new(ilo_bin())
        .args(["run", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x00];
    assert!(
        out.stdout.starts_with(&expected),
        "expected stdout to start with {expected:?}, got {:?}",
        out.stdout
    );
}

#[test]
fn token_density_hex_floor_div_val_const_and_between_cross_engine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dense.@");
    let src = "\
val red=0xe31927;off=-3;lim=10
f x:n>n
  q=// x 2
  in-rng=between q off lim
  ?in-rng (+ red q) 0
shadow x:n>n
  red=+ x 1
  red
main>n
  + (f 7) (shadow 5)
";
    std::fs::write(&path, src).unwrap();

    // Expected: f(7) => q = floor(7/2) = 3, between(3, -3, 10) = true => 0xe31927 + 3 = 14883114
    //           shadow(5) => local `red` shadows top-level `val red` => 6
    //           total = 14883120
    let expected = "14883120";

    // Check --strict passes with 0 errors/warnings
    let chk = Command::new(ilo_bin())
        .args(["check", "--strict", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "check --strict failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    // Run on default VM and --jit — both must match identically
    for extra in [&[][..], &["--jit"][..]] {
        let mut cmd = Command::new(ilo_bin());
        cmd.args(extra).arg(path.to_str().unwrap());
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "engine {extra:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            expected,
            "engine {extra:?} output mismatch"
        );
    }

    // Also verify tree interpreter directly, plus clear round-trip and format_for_roundtrip
    let tokens = ilo::lexer::lex(src).unwrap();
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
    let (raw_prog, errs) = ilo::parser::parse(spans);
    assert!(errs.is_empty(), "parse errors: {errs:?}");
    let rt_src = ilo::codegen::fmt::format_for_roundtrip(&raw_prog);
    assert!(
        rt_src.contains("val red="),
        "format_for_roundtrip must preserve val constants: {rt_src}"
    );
    let clear_src = ilo::clear::format_clear(&raw_prog);
    let clear_parsed = ilo::clear::parse_clear(&clear_src)
        .unwrap_or_else(|e| panic!("clear round-trip failed: {e}\n{clear_src}"));
    let mut prog = clear_parsed;
    ilo::ast::resolve_aliases(&mut prog);
    let tree_val = ilo::interpreter::run(&prog, Some("main"), vec![]).unwrap();
    assert_eq!(tree_val.to_string(), expected);

    // Verify ilo build --py emits working Python for `val`, `between`, and float `// 1 0.1 == 10`
    let py_src = dir.path().join("py_test.@");
    let py_out = dir.path().join("py_test.py");
    std::fs::write(
        &py_src,
        "val k=10\nmain>n;?h (between (// 1 0.1) k k) k 0\n",
    )
    .unwrap();
    let build_py = Command::new(ilo_bin())
        .args([
            "build",
            py_src.to_str().unwrap(),
            "--py",
            "-o",
            py_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        build_py.status.success(),
        "ilo build --py failed: {}",
        String::from_utf8_lossy(&build_py.stderr)
    );
    let py_code = std::fs::read_to_string(&py_out).unwrap();
    let py_run = Command::new("python3")
        .args(["-c", &format!("{py_code}\nprint(int(main()))")])
        .output()
        .unwrap();
    assert!(
        py_run.status.success(),
        "python3 failed: {}\n{py_code}",
        String::from_utf8_lossy(&py_run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&py_run.stdout).trim(), "10");

    // Verify negative floor division: // -3 2 == -2 (not truncated -1)
    let neg = dir.path().join("neg.@");
    std::fs::write(&neg, "main>n;// -3 2\n").unwrap();
    for extra in [&[][..], &["--jit"][..]] {
        let mut cmd = Command::new(ilo_bin());
        cmd.args(extra).arg(neg.to_str().unwrap());
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-2");
    }
}

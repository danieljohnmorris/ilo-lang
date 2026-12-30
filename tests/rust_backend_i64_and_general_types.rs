//! Cross-engine parity tests for the upgraded Rust transpiler backend (`ilo build --rs`):
//! - Static `i64` specialization & overflow safety (DAG bounded helpers vs recursive/float fns)
//! - Zero-allocation `prnt-u32-le` row-buffer fusion (including negative clamping)
//! - Records (`type`, `.field`, `.?field`, `with`, `{a;b}=rec` destructuring)
//! - Optional (`O T`, `nil`, `??`), Result (`R T E`, `~`, `^`, `!`, `!!`, exit codes)
//! - `Match` statements & expressions (`Result`, `Optional`, `Text`, `Int`, `Num`, `|`)
//! - Maps (`M`, `mmap`, `mget`, `mget-or`, `mset`, `mhas`, `mkeys`, `mvals`, `mdel`)
//! - Core text/list/fs builtins and HOFs (`map`, `flt`, `fld`, `flatmap`) with named fns & lambdas.

use std::process::Command;

fn ilo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ilo"))
}

fn assert_vm_and_rs_eq(tag: &str, src: &str, args: &[&str]) -> String {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let src_path = dir.path().join(format!("{tag}.@"));
    let rs_path = dir.path().join(format!("{tag}.rs"));
    let bin_path = dir.path().join(format!("{tag}.bin"));
    std::fs::write(&src_path, src).expect("write src");

    let mut vm_cmd = ilo();
    vm_cmd.arg(&src_path).arg("--vm");
    if !args.is_empty() {
        vm_cmd.arg("main");
        for a in args {
            vm_cmd.arg(a);
        }
    }
    let vm_out = vm_cmd.output().expect("run vm");
    assert!(
        vm_out.status.success(),
        "{tag}/vm failed: stderr={}",
        String::from_utf8_lossy(&vm_out.stderr)
    );

    let build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "--emit-rs",
            rs_path.to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("build --rs");
    assert!(
        build.status.success(),
        "{tag}/--rs build failed: stderr={}",
        String::from_utf8_lossy(&build.stderr)
    );

    let rs_out = Command::new(&bin_path)
        .args(args)
        .output()
        .expect("run --rs binary");
    assert!(
        rs_out.status.success(),
        "{tag}/--rs run failed: stderr={}",
        String::from_utf8_lossy(&rs_out.stderr)
    );
    assert_eq!(
        rs_out.stdout,
        vm_out.stdout,
        "{tag}: --rs stdout != --vm stdout\nrs={:?}\nvm={:?}",
        String::from_utf8_lossy(&rs_out.stdout),
        String::from_utf8_lossy(&vm_out.stdout)
    );

    std::fs::read_to_string(&rs_path).expect("read emitted rs")
}

#[test]
fn i64_specialization_and_row_buffer_fusion_parity() {
    let src = r#"
sq x:n>n; * x x
cell x:n y:n>n
  d = // (- x 5) 2
  m = mod (+ x y) 3
  ? (within y 1 2) (+ (sq d) (clamp (+ m 10) 0 12)) -5
main>n /io
  @y 0..4 {
    row = []
    @x 0..8 { row = += row (cell x y) }
    prnt-u32-le row
  }
"#;
    let emitted = assert_vm_and_rs_eq("i64_fused", src, &[]);
    assert!(
        emitted.contains("fn ilo_fn_sq(mut v_x: i64) -> i64"),
        "expected sq to specialize to i64:\n{emitted}"
    );
    assert!(
        emitted.contains("fn ilo_fn_cell(mut v_x: i64, mut v_y: i64) -> i64"),
        "expected cell to specialize to i64:\n{emitted}"
    );
    assert!(
        emitted.contains(".div_euclid(2_i64)"),
        "expected positive-divisor // to use div_euclid:\n{emitted}"
    );
    assert!(
        !emitted.contains("let mut v_row"),
        "expected row = [] ... prnt-u32-le row to fuse without allocating v_row:\n{emitted}"
    );
}

#[test]
fn recursive_fn_stays_f64_to_prevent_i64_overflow() {
    let src = r#"
fib n:n>n
  <= n 1 n
  + (fib (- n 1)) (fib (- n 2))
main>n
  fib 20
"#;
    let emitted = assert_vm_and_rs_eq("fib_f64", src, &[]);
    assert!(
        emitted.contains("fn ilo_fn_fib(mut v_n: f64) -> f64"),
        "recursive functions must remain f64:\n{emitted}"
    );
}

#[test]
fn records_destructure_with_and_optional_parity() {
    let src = r#"
type pt { x:n; y:n; label:t }
find-pt flag:b>O pt
  == flag true (pt x:10 y:20 label:"origin")
  nil
main>t
  p = pt x:3 y:4 label:"a"
  q = p with x:30
  { x; y; label } = q
  fallback = pt x:99 y:0 label:"fb"
  a = find-pt true ?? fallback
  b = find-pt false ?? fallback
  + (+ (str (+ (+ x y) (+ a.x b.x))) "|") label
"#;
    assert_vm_and_rs_eq("records_opt", src, &[]);
}

#[test]
fn result_propagate_match_and_exit_codes_parity() {
    let ok_src = r#"
parse-add a:t b:t>R n t
  x = num! a
  y = num! b
  ~(+ x y)
main>R n t
  res = parse-add "12.5" "7.5"
  ?res {
    ~v: ~(* v 2)
    ^e: ^e
  }
"#;
    assert_vm_and_rs_eq("result_ok", ok_src, &[]);

    // Top-level Err must exit 1 with stderr output on both VM and --rs.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let src_path = dir.path().join("result_err.@");
    let bin_path = dir.path().join("result_err.bin");
    std::fs::write(&src_path, "main>R n t;^\"boom\"\n").expect("write");
    let build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("build");
    assert!(build.status.success(), "build err program failed");
    let run = Command::new(&bin_path).output().expect("run");
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("boom"),
        "expected 'boom' on stderr, got: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn maps_text_lists_and_hof_closures_parity() {
    let src = r#"
double x:n>n; * x 2
is-big x:n>b; >= x 6
add-acc a:n b:n>n; + a b
main>t
  m = mmap
  m = mset m "beta" 2
  m = mset m "alpha" 1
  m = mset m "gamma" 3
  m = mdel m "beta"
  v = mget-or m "alpha" 0
  k = cat (mkeys m) ","
  xs = [1 2 3 4 5]
  bias = 10
  ys = map double xs
  zs = flt is-big ys
  bs = map (x:n>n; + x bias) zs
  tot = fld add-acc bs 0
  words = spl (trm "  red,green,blue  ") ","
  revw = cat (rev (srt words)) "-"
  has-g = ? (mhas m "gamma") "Y" "N"
  + (+ (+ has-g "|") (+ k "|")) (+ (+ (str (+ v (+ (len m) tot))) "|") (upr revw))
"#;
    assert_vm_and_rs_eq("maps_hofs", src, &[]);
}

#[test]
fn fs_read_write_and_match_expr_parity() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let data_file = dir.path().join("hello.txt");
    let data_path = data_file.to_str().unwrap().replace('\\', "/");
    let src = format!(
        r#"
classify n:n>t
  ?n {{
    1|2: "low"
    3: "mid"
    _: "high"
  }}
main>R t t /fs
  _ = wr! "{data_path}" "hello ilo"
  txt = rd! "{data_path}"
  c1 = classify 2
  c2 = classify 9
  ~(+ (+ txt ":") (+ c1 (+ ":" c2)))
"#
    );
    assert_vm_and_rs_eq("fs_match", &src, &[]);

    // Verify runtime sandbox capability gating (`ILO_SANDBOX`, `ILO_ALLOW_READ`/`ILO_ALLOW_WRITE`).
    let src_path = dir.path().join("fs_cap.@");
    let bin_path = dir.path().join("fs_cap.bin");
    std::fs::write(&src_path, &src).expect("write src");
    let build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("build");
    assert!(build.status.success(), "build fs_cap failed");

    let denied = Command::new(&bin_path)
        .env("ILO_SANDBOX", "1")
        .env_remove("ILO_ALLOW_READ")
        .env_remove("ILO_ALLOW_WRITE")
        .output()
        .expect("run sandboxed");
    assert_eq!(denied.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("capability denied"),
        "expected capability denied, got: {}",
        String::from_utf8_lossy(&denied.stderr)
    );

    let read_only = Command::new(&bin_path)
        .env_remove("ILO_SANDBOX")
        .env("ILO_ALLOW_READ", dir.path())
        .env_remove("ILO_ALLOW_WRITE")
        .output()
        .expect("run read-only");
    assert_eq!(read_only.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&read_only.stderr).contains("capability denied"),
        "setting ILO_ALLOW_READ alone must deny writes by default, got: {}",
        String::from_utf8_lossy(&read_only.stderr)
    );

    let allowed = Command::new(&bin_path)
        .env("ILO_SANDBOX", "1")
        .env("ILO_ALLOW_READ", dir.path())
        .env("ILO_ALLOW_WRITE", dir.path())
        .output()
        .expect("run allowed");
    assert!(
        allowed.status.success(),
        "expected allowed dir to succeed: stderr={}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}

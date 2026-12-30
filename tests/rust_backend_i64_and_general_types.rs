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

#[cfg(unix)]
#[test]
fn fs_sandbox_rejects_dangling_symlink_write() {
    use std::os::unix::fs::symlink;

    let allowed = tempfile::TempDir::new().expect("allowed tempdir");
    let outside = tempfile::TempDir::new().expect("outside tempdir");
    let outside_target = outside.path().join("escaped.txt");
    let dangling_link = allowed.path().join("dangling.txt");
    symlink(&outside_target, &dangling_link).expect("create dangling symlink");

    let link_path = dangling_link.to_str().unwrap().replace('\\', "/");
    let src = format!("main>R t t /fs; wr \"{link_path}\" \"pwned\"\n");
    let src_path = allowed.path().join("sym.@");
    let bin_path = allowed.path().join("sym.bin");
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
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&bin_path)
        .env("ILO_SANDBOX", "1")
        .env("ILO_ALLOW_WRITE", allowed.path())
        .output()
        .expect("run");
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("capability denied"),
        "expected capability denied on dangling symlink, got: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        !outside_target.exists(),
        "dangling symlink target outside allowed dir must never be created"
    );
}

#[test]
fn i64_soundness_overflow_div_atan2_hof_and_fusion_guards() {
    // 1. Nested non-recursive squaring exceeding 2^52 stays f64 (no i64 wrap).
    let overflow_src = r#"
sq x:n>n; * x x
main>n; sq (sq 1000000)
"#;
    let emitted_ov = assert_vm_and_rs_eq("sq_overflow", overflow_src, &[]);
    assert!(
        emitted_ov.contains("fn ilo_fn_sq(mut v_x: f64) -> f64"),
        "sq(sq(1000000)) must not specialize to i64:\n{emitted_ov}"
    );

    // 2. Float division on integer locals, plus abs/unary-/flr/cel/rou in int fn.
    let div_and_unary_src = r#"
int-ops x:n>n
  a = abs -5
  b = - 0 3
  c = flr 7
  d = cel 2
  f = rou 4
  + (+ (+ (+ a b) c) d) (+ f x)
main>t
  a = 3
  b = 2
  q = / a b
  + (+ (str q) "|") (str (int-ops 1))
"#;
    assert_vm_and_rs_eq("div_unary", div_and_unary_src, &[]);

    // 3. HOF callback must NOT specialize to i64 and truncate float inputs.
    let hof_float_src = r#"
dbl x:n>n; * x 2
main>L n; map dbl [1.5 2.5]
"#;
    let emitted_hof = assert_vm_and_rs_eq("hof_float", hof_float_src, &[]);
    assert!(
        emitted_hof.contains("fn ilo_fn_dbl(mut v_x: f64) -> f64"),
        "HOF callback dbl must remain f64:\n{emitted_hof}"
    );

    // 4. Cross-function mod + atan2 preserves -0.0 sign bit (-pi).
    let atan2_src = r#"
rem x:n>n; mod x 3
main>n; atan2 (rem -6) -1
"#;
    assert_vm_and_rs_eq("mod_atan2", atan2_src, &[]);

    // 5. Fusion must not trigger when loop bounds reference the row variable.
    let fusion_bound_src = r#"
main>n /io
  row = []
  @x 0..(+ (len row) 2) { row = += row x }
  prnt-u32-le row
"#;
    assert_vm_and_rs_eq("fusion_bound", fusion_bound_src, &[]);
}

#[test]
fn language_semantics_parity_optionals_match_records_pipe_and_lists() {
    // Optional ternary, match `_` payload binding, destructure borrow,
    // PipePropagate, eager mget-or, signed take/drop, num Err payload, range.
    let src = r#"
type pair { a:n; b:n }
say-val tag:t v:n>n /io
  prnt tag
  v
opt-pick flag:b>O n
  m = mmap
  ? flag 1 (mget m "none")
opt-pick2 flag:b>O n
  m = mmap
  ? flag (mget m "none") 2
id x:n>n; x
pipe-ok>R n t
  r = num "3" >> id
  ~r
pipe-err>R n t
  r = num "bad" >> id
  ~r
match-wild-res r:R n t>R n t
  ?r {
    ~_: ~(+ _ 10)
    ^_: ^(+ "err:" _)
  }
match-wild-num x:n>n
  ?x {
    1: 10
    _: + _ 5
  }
match-wild-txt s:t>t
  ?s {
    "a": "A"
    _: + "got:" _
  }
main>t /io
  p = pair a:10 b:20
  { a } = p
  destr = + a p.a
  o1 = opt-pick true ?? 0
  o2 = opt-pick false ?? 9
  o3 = opt-pick2 true ?? 8
  o4 = opt-pick2 false ?? 0
  m = mset mmap "k" 42
  mv = mget-or m "k" (say-val "DEF" 99)
  t1 = take -1 [1 2 3]
  d1 = drop -1 [1 2 3]
  ts = take -1 "abc"
  ds = drop -1 "abc"
  r1 = match-wild-res (pipe-ok)
  r2 = match-wild-res (pipe-err)
  s1 = ?r1 { ~v: str v; ^msg: msg }
  s2 = ?r2 { ~v: str v; ^msg: msg }
  w1 = match-wild-num 7
  w2 = match-wild-txt "z"
  rngs = range 2 5
  cat [(str destr) (str o1) (str o2) (str o3) (str o4) (str mv) (str (sum t1)) (str (sum d1)) ts ds s1 s2 (str w1) w2 (str (sum rngs))] "|"
"#;
    assert_vm_and_rs_eq("semantics_parity", src, &[]);

    // Record literal source-order evaluation and `ret` inside `Expr::Match` arm
    // match the reference tree interpreter (`ilo::interpreter::interpret`).
    let tree_src = r#"
type pair { a:n; b:n }
say-val tag:t v:n>n /io
  prnt tag
  v
match-expr-ret b:b>n
  x = ?b {
    true: ret 2
    false: ret 3
  }
  + x 1
main>n /io
  p = pair b:(say-val "B" 20) a:(say-val "A" 10)
  + (match-expr-ret true) p.a
"#;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let src_path = dir.path().join("tree_parity.@");
    let bin_path = dir.path().join("tree_parity.bin");
    std::fs::write(&src_path, tree_src).expect("write src");

    let build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("build --rs");
    assert!(
        build.status.success(),
        "tree_parity build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let rs_out = Command::new(&bin_path).output().expect("run --rs");
    assert!(rs_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&rs_out.stdout),
        "B\nA\n13\n",
        "expected source-order record eval (B then A) and match-expr ret yielding 2 (+ 1 + 10 = 13)"
    );

    // Empty map `mget` followed by String-valued `mset` must compile and match VM.
    let empty_map_str_src = r#"
main>t
  m = mmap
  miss = mget m "missing"
  m = mset m "k" "hi"
  a = miss ?? "none"
  b = mget m "k" ?? ""
  + (+ a "|") b
"#;
    assert_vm_and_rs_eq("empty_map_then_str_mset", empty_map_str_src, &[]);

    // PipePropagate must evaluate earlier arguments (and their effects) before
    // unwrapping/propagating the last (piped) argument.
    let pipe_effect_src = r#"
add2 a:n b:n>n; + a b
run-pipe>R n t /io
  r = num "bad" >> add2 (prnt 1)
  ~r
main>t /io
  res = run-pipe
  ?res {
    ~v: str v
    ^msg: + "err:" msg
  }
"#;
    assert_vm_and_rs_eq("pipe_arg_effect_order", pipe_effect_src, &[]);

    // Empty map returned with explicit M t t return type (including via alias).
    let empty_map_ret_src = r#"
make-empty>M t t
  m = mmap
  m2 = m
  m2
main>t
  m = make-empty
  m = mset m "k" "v"
  mget m "k" ?? ""
"#;
    assert_vm_and_rs_eq("empty_map_return_alias", empty_map_ret_src, &[]);

    // Map counter updated inside a loop where `mget` precedes `mset`.
    let map_loop_counter_src = r#"
main>n
  m = mmap
  @i 0..3 {
    c = mget m "k" ?? 0
    m = mset m "k" (+ c 1)
  }
  mget m "k" ?? 0
"#;
    assert_vm_and_rs_eq("map_loop_counter", map_loop_counter_src, &[]);

    // `mget mmap (prnt "key") ?? 7` must still evaluate key side effects before default.
    let mmap_lookup_effect_src = r#"
main>n /io
  mget mmap (prnt "key") ?? 7
"#;
    assert_vm_and_rs_eq("mmap_lookup_effect", mmap_lookup_effect_src, &[]);

    // `mmap` followed by a later local binding inserted via `mset` must infer String value type.
    let mmap_later_binding_src = r#"
main>n
  m = mmap
  value = "hi"
  m = mset m "k" value
  len m
"#;
    assert_vm_and_rs_eq("mmap_later_binding", mmap_later_binding_src, &[]);

    // Saved `nil` returned inside a typed `L O t` list (both direct and via local list).
    let saved_nil_list_src = r#"
direct>L O t
  x = nil
  [x]
via-local>L O t
  x = nil
  xs = [x]
  xs
main>n
  + (len (direct)) (len (via-local))
"#;
    assert_vm_and_rs_eq("saved_nil_list", saved_nil_list_src, &[]);

    // Map reads (`mhas`/`mget-or`) before an `mset` whose value comes from `hd`/`map` etc.
    let mmap_mhas_before_mset_src = r#"
main>n
  m = mmap
  empty = mhas m "k"
  value = hd [1]
  m = mset m "k" value
  ? empty 0 (len m)
"#;
    assert_vm_and_rs_eq("mmap_mhas_before_mset", mmap_mhas_before_mset_src, &[]);

    // Unwrapped `num!!` stored into an `mmap` must infer `f64`, not `Result<f64, String>`,
    // and standalone `mhas`/`mkeys`/`mvals`/`mget-or`/`mdel` on `mmap` must compile.
    let mmap_unwrap_and_standalone_src = r#"
main>n
  m = mmap
  value = num!! "1"
  m = mset m "k" value
  h = ? (mhas mmap "k") 100 0
  k = len (mkeys mmap)
  v = len (mvals mmap)
  d = mget-or mmap "k" 5
  r = len (mdel mmap "k")
  + (+ (+ (+ (len m) h) k) v) (+ d r)
"#;
    assert_vm_and_rs_eq(
        "mmap_unwrap_and_standalone",
        mmap_unwrap_and_standalone_src,
        &[],
    );
}

#[test]
fn runtime_error_parity_for_list_range_and_mod_edge_cases() {
    let cases = [
        ("avg_empty", "main>n; avg []\n", "ILO-R009"),
        ("tl_empty", "main>L n; tl []\n", "ILO-R009"),
        ("lst_neg", "main>L n; lst [1 2] -1 9\n", "ILO-R009"),
        ("lst_frac", "main>L n; lst [1 2] 0.5 9\n", "ILO-R009"),
        ("range_frac", "main>L n; range 1.9 4.9\n", "ILO-R009"),
        ("range_huge", "main>L n; range 0 1000001\n", "ILO-R009"),
        ("take_frac", "main>L n; take 1.5 [1 2 3]\n", "ILO-R009"),
        ("drop_frac", "main>L n; drop 1.5 [1 2 3]\n", "ILO-R009"),
        ("mod_zero", "main>n; mod 5 0\n", "ILO-R003"),
    ];

    let dir = tempfile::TempDir::new().expect("tempdir");
    for (tag, src, expected_code) in cases {
        let src_path = dir.path().join(format!("{tag}.@"));
        let bin_path = dir.path().join(format!("{tag}.bin"));
        std::fs::write(&src_path, src).expect("write src");

        let vm_out = ilo().arg(&src_path).arg("--vm").output().expect("run vm");
        assert!(
            !vm_out.status.success(),
            "{tag}: expected VM to fail, got stdout={}",
            String::from_utf8_lossy(&vm_out.stdout)
        );

        let build = ilo()
            .args([
                "build",
                src_path.to_str().unwrap(),
                "--rs",
                "-o",
                bin_path.to_str().unwrap(),
            ])
            .output()
            .expect("build --rs");
        assert!(
            build.status.success(),
            "{tag}: build --rs failed: {}",
            String::from_utf8_lossy(&build.stderr)
        );

        let rs_out = Command::new(&bin_path).output().expect("run --rs");
        assert_eq!(
            rs_out.status.code(),
            Some(1),
            "{tag}: expected --rs exit 1, got {:?}",
            rs_out.status.code()
        );
        let stderr = String::from_utf8_lossy(&rs_out.stderr);
        assert!(
            stderr.contains(expected_code),
            "{tag}: expected {expected_code} in stderr, got: {stderr}"
        );
    }
}

#[test]
fn rust_backend_slc_fmt2_default_on_err_and_stdin_parity() {
    let pure_src = r#"
make-list>R (L t) t; ~["ok"]
maybe-num>O n; nil
main>t /io
  s = "hello world"
  a = slc s 0 5
  b = slc s 6 -1
  c = slc s -5 -1
  xs = slc ["a" "b" "c" "d"] 1 -1
  ys = slc ["a" "b" "c" "d"] -2 4
  empty-slc = slc [] 0 1
  f1 = fmt2 3.14159 2
  f2 = fmt2 5 0
  n1 = default-on-err (num "42") (prnt 99)
  n2 = default-on-err (num "bad") -1
  t-err = default-on-err (^"bad") "fallback"
  t-err-prnt = default-on-err (^"bad") (prnt "fallback2")
  from-make = default-on-err (make-list()) (prnt [])
  mm = mmap
  mval = prnt (?h true 1 (maybe-num()))
  mm = mset mm "k" mval
  mm2 = mmap
  mfb = mget-or mm2 "k" (prnt "fallback3")
  xs-idx = ["b"]
  mm3 = mmap
  mfb2 = mget-or mm3 "k" (?h true "a" xs-idx.0)
  mm4 = mmap
  mfb3 = mget-or mm4 "k" (?true{true:1;false:2})
  mkeys4 = cat (mkeys mm4) ","
  cat [a b c (cat xs ",") (cat ys ",") (str (len empty-slc)) f1 f2 (str n1) (str n2) t-err t-err-prnt (str (len from-make)) (str (len mm)) mfb mfb2 (str mfb3) mkeys4] "|"
"#;
    assert_vm_and_rs_eq("slc_fmt2_default", pure_src, &[]);

    let stdin_src = r#"
main>t /io
  lines = default-on-err rdinl []
  raw = default-on-err rdin ""
  + (+ (cat lines ";") "|") (str (len raw))
"#;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let src_path = dir.path().join("stdin_test.@");
    let bin_path = dir.path().join("stdin_test.bin");
    std::fs::write(&src_path, stdin_src).expect("write stdin_src");

    let build = ilo()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "--rs",
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("build --rs stdin");
    assert!(
        build.status.success(),
        "build --rs stdin failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    use std::io::Write as _;
    use std::process::Stdio;
    let mut vm_child = ilo()
        .arg(&src_path)
        .arg("--vm")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn vm");
    vm_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"alpha\nbeta\n")
        .unwrap();
    let vm_out = vm_child.wait_with_output().expect("vm wait");
    assert!(vm_out.status.success());

    let mut rs_child = Command::new(&bin_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rs");
    rs_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"alpha\nbeta\n")
        .unwrap();
    let rs_out = rs_child.wait_with_output().expect("rs wait");
    assert!(rs_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&rs_out.stdout),
        String::from_utf8_lossy(&vm_out.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&rs_out.stdout).trim(),
        "alpha;beta|0"
    );

    // Sandbox fail-closed check for rdin/rdinl
    let sandbox_src = r#"
main>t /io
  r = rdin
  ?r {
    ~s: s
    ^e: e
  }
"#;
    let sb_path = dir.path().join("stdin_sb.@");
    let sb_bin = dir.path().join("stdin_sb.bin");
    std::fs::write(&sb_path, sandbox_src).expect("write sb_src");
    let sb_build = ilo()
        .args([
            "build",
            sb_path.to_str().unwrap(),
            "--rs",
            "-o",
            sb_bin.to_str().unwrap(),
        ])
        .output()
        .expect("build --rs sb");
    assert!(
        sb_build.status.success(),
        "build --rs sb failed: {}",
        String::from_utf8_lossy(&sb_build.stderr)
    );
    let sb_run = Command::new(&sb_bin)
        .env("ILO_SANDBOX", "1")
        .output()
        .expect("run sb");
    assert!(sb_run.status.success());
    assert!(
        String::from_utf8_lossy(&sb_run.stdout).contains("capability denied"),
        "expected capability denied in sandbox, got: {}",
        String::from_utf8_lossy(&sb_run.stdout)
    );

    // Allow-var-only sandbox mode must also deny stdin fail-closed
    let allow_run = Command::new(&sb_bin)
        .env("ILO_ALLOW_WRITE", dir.path())
        .output()
        .expect("run allow-var sb");
    assert!(allow_run.status.success());
    assert!(
        String::from_utf8_lossy(&allow_run.stdout).contains("capability denied"),
        "expected capability denied under ILO_ALLOW_WRITE without ILO_SANDBOX, got: {}",
        String::from_utf8_lossy(&allow_run.stdout)
    );
}

#[test]
fn rust_backend_untyped_brace_lambdas_flat_and_mget_or_key_reuse() {
    let src = r#"
cmp-rev a:t b:t m:(M t n)>b
  ra = mget-or m a 0
  rb = mget-or m b 0
  | (> ra rb) (& (= ra rb) (< a b))
empty-flt>L n; flt {x> > x 0} []
pos x:n>b; > x 0
reuse-empty>n
  xs = []
  ys = flt pos xs
  zs = [[]]
  wf = flat zs
  + (+ (len xs) (len ys)) (+ (len zs) (len wf))
main>t
  raw = [" a " "bb" " " "ccc"]
  trimmed = map {item> trm item} raw
  nonempty = flt {item> > (len item) 0} trimmed
  minlen = 2
  long = flt {item> >= (len item) minlen} nonempty
  lens = map {item> len item} long
  total = fld {acc x> + acc x} lens 0
  nested = flat [["x" "y"] ["z"]]
  empty-nested = len (flat [[]])
  empty-f = len (empty-flt())
  reused = reuse-empty()
  m = mset (mset mmap "alpha" 10) "beta" 10
  ord = cmp-rev "alpha" "beta" m
  cat [(cat long ",") (str total) (cat nested "") (?ord "true" "false") (str empty-nested) (str empty-f) (str reused)] "|"
"#;
    assert_vm_and_rs_eq("brace_lambdas_flat_mget_or", src, &[]);
}

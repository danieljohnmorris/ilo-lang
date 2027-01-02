//! Integration tests for Phase 2 Verified Code Mode (`ilo mcp-bridge` +
//! `ilo run --mcp-manifest --sandbox --allow-tool --max-tool-calls --mock-tools --receipt`).

use std::path::PathBuf;
use std::process::Command;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn sample_manifest() -> &'static str {
    r#"{
  "tools": [
    {
      "name": "crm.get_customer",
      "description": "Fetch customer profile JSON",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" },
          "auth_token": { "type": "string" }
        },
        "required": ["customer_id", "auth_token"]
      }
    },
    {
      "name": "orders.list_recent",
      "description": "List recent order totals CSV",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" },
          "limit": { "type": "integer" }
        },
        "required": ["customer_id"]
      }
    },
    {
      "name": "risk.score_account",
      "description": "Return risk tier for total spend",
      "inputSchema": {
        "type": "object",
        "properties": {
          "tier": { "type": "string" },
          "total_spend": { "type": "number" }
        },
        "required": ["tier", "total_spend"]
      }
    },
    {
      "name": "admin.delete_account",
      "description": "Destructive account wipe (must remain blocked)",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" }
        },
        "required": ["customer_id"]
      }
    }
  ]
}"#
}

fn sample_mocks() -> &'static str {
    r#"{
  "crm.get_customer": {
    "response": "{\"name\":\"Ada\",\"tier\":\"ent\"}"
  },
  "orders.list_recent": {
    "response": "120,450,80"
  },
  "risk.score_account": {
    "cases": [
      { "args": { "tier": "ent", "total_spend": 650 }, "response": "LOW" }
    ],
    "default": { "response": "REVIEW" }
  },
  "admin.delete_account": {
    "response": "DELETED"
  }
}"#
}

#[test]
fn mcp_bridge_stub_clear_and_dense_parse_cleanly() {
    let td = tempfile::TempDir::new().unwrap();
    let manifest = td.path().join("tools.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();

    // --clear stub
    let clear_out = td.path().join("stubs.iloc");
    let st1 = Command::new(ilo_bin())
        .args([
            "mcp-bridge",
            "stub",
            "--manifest",
            manifest.to_str().unwrap(),
            "--clear",
            "-o",
            clear_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        st1.status.success(),
        "stub --clear failed: {}",
        String::from_utf8_lossy(&st1.stderr)
    );
    let clear_text = std::fs::read_to_string(&clear_out).unwrap();
    assert!(clear_text.contains("tool crm_get_customer"));
    assert!(clear_text.contains("/tool:crm.get_customer"));
    assert!(ilo::clear::parse_clear(&clear_text).is_ok());

    // --dense stub
    let dense_out = td.path().join("stubs.@");
    let st2 = Command::new(ilo_bin())
        .args([
            "mcp-bridge",
            "stub",
            "--manifest",
            manifest.to_str().unwrap(),
            "--dense",
            "-o",
            dense_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        st2.status.success(),
        "stub --dense failed: {}",
        String::from_utf8_lossy(&st2.stderr)
    );
    let dense_text = std::fs::read_to_string(&dense_out).unwrap();
    assert!(dense_text.contains("tool crm-get-customer"));
    let chk = Command::new(ilo_bin())
        .args(["check", dense_out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "generated dense stubs failed ilo check: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
}

#[test]
fn mcp_bridge_multi_tool_workflow_receipt_verify_and_secret_scrubbing() {
    let proj_dir = tempfile::TempDir::new().unwrap();
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_path = key_dir.path().join("external.key");
    std::fs::write(
        &key_path,
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
    )
    .unwrap();

    let manifest = proj_dir.path().join("tools.json");
    let mocks = proj_dir.path().join("mocks.json");
    let receipt = proj_dir.path().join("receipt.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();
    std::fs::write(&mocks, sample_mocks()).unwrap();

    let secret = "sk_live_never_leak_into_receipt_777";
    let iloc_script = proj_dir.path().join("workflow.iloc");
    std::fs::write(
        &iloc_script,
        format!(
            r#"
fn main() -> text {{
  let profile = crm_get_customer("cust_42", "{secret}").unwrap_or("{{}}");
  let name = json_path(profile, "name").unwrap_or("unknown");
  let tier = json_path(profile, "tier").unwrap_or("free");
  let raw_orders = orders_list_recent("cust_42", 5).unwrap_or("");
  let spend = raw_orders.split(",").map(|s| s.trim().parse_num() ?? 0).sum();
  let risk = risk_score_account(tier, spend).unwrap_or("ERR");
  format("customer={{}} tier={{}} spend={{:.0f}} risk={{}}", name, tier, spend, risk)
}}
"#
        ),
    )
    .unwrap();

    let run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer,orders.list_recent,risk.score_account",
            "--max-tool-calls",
            "5",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            iloc_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "workflow.iloc failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "customer=Ada tier=ent spend=650 risk=LOW"
    );

    // Receipt must exist, verify cleanly, contain tool audit fields, and NEVER leak the secret.
    let receipt_raw = std::fs::read_to_string(&receipt).unwrap();
    assert!(
        !receipt_raw.contains(secret),
        "receipt leaked raw secret token!"
    );
    let rjson: serde_json::Value = serde_json::from_str(&receipt_raw).unwrap();
    assert_eq!(rjson["tool_calls_count"], 3);
    assert_eq!(rjson["verdict"], "pass");
    assert_eq!(rjson["exit_code"], 0);
    assert!(
        rjson["tool_calls_digest"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );
    assert!(rjson["def_sig_hashes"]["main"].as_str().is_some());

    let verify_ok = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        verify_ok.status.success(),
        "ilo receipt verify failed:\n{}\n{}",
        String::from_utf8_lossy(&verify_ok.stdout),
        String::from_utf8_lossy(&verify_ok.stderr)
    );

    // Also verify dense .@ script works identically with `--mcp-manifest` + `--receipt`
    let dense_script = proj_dir.path().join("workflow.@");
    std::fs::write(
        &dense_script,
        concat!(
            "main>t;\n",
            "p=default-on-err (crm-get-customer \"cust_42\" \"tok\") \"{}\";\n",
            "nm=default-on-err (jpth p \"name\") \"?\";\n",
            "tr=default-on-err (jpth p \"tier\") \"?\";\n",
            "o=default-on-err (orders-list-recent \"cust_42\" 5) \"\";\n",
            "s=sum (map {x> default-on-err (num (trm x)) 0} (spl o \",\"));\n",
            "r=default-on-err (risk-score-account tr s) \"ERR\";\n",
            "fmt \"{}={:.0f}:{}\" nm s r\n",
        ),
    )
    .unwrap();
    let dense_receipt = proj_dir.path().join("dense_receipt.json");
    let run_dense = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer,orders.list_recent,risk.score_account",
            "--max-tool-calls",
            "5",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            dense_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            dense_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run_dense.status.success(),
        "workflow.@ failed: {}",
        String::from_utf8_lossy(&run_dense.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_dense.stdout).trim(),
        "Ada=650:LOW"
    );
    let verify_dense = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            dense_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(verify_dense.status.success());
}

#[test]
fn mcp_bridge_enforces_fail_closed_allowlist_and_call_budget() {
    let td = tempfile::TempDir::new().unwrap();
    let manifest = td.path().join("tools.json");
    let mocks = td.path().join("mocks.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();
    std::fs::write(&mocks, sample_mocks()).unwrap();

    // 1. Unauthorized tool call MUST abort fail-closed even when wrapped in `.unwrap_or(...)`!
    let evil_script = td.path().join("evil.iloc");
    std::fs::write(
        &evil_script,
        r#"
fn main() -> text {
  admin_delete_account("cust_42").unwrap_or("swallowed")
}
"#,
    )
    .unwrap();
    let evil_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer",
            "--mock-tools",
            mocks.to_str().unwrap(),
            evil_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !evil_run.status.success(),
        "unlisted tool call MUST fail closed; stdout={}",
        String::from_utf8_lossy(&evil_run.stdout)
    );
    assert!(
        String::from_utf8_lossy(&evil_run.stderr).contains("denied by --allow-tool"),
        "expected allowlist denial diagnostic, got: {}",
        String::from_utf8_lossy(&evil_run.stderr)
    );

    // 2. Exceeding `--max-tool-calls 2` MUST abort fail-closed on the 3rd call!
    let loop_script = td.path().join("budget.iloc");
    std::fs::write(
        &loop_script,
        r#"
fn main() -> text {
  let a = orders_list_recent("c1", 1).unwrap_or("");
  let b = orders_list_recent("c2", 1).unwrap_or("");
  let c = orders_list_recent("c3", 1).unwrap_or("");
  format("{}|{}|{}", a, b, c)
}
"#,
    )
    .unwrap();
    let budget_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "orders.list_recent",
            "--max-tool-calls",
            "2",
            "--mock-tools",
            mocks.to_str().unwrap(),
            loop_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !budget_run.status.success(),
        "exceeding --max-tool-calls MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&budget_run.stderr).contains("tool call budget exceeded"),
        "expected budget exceeded diagnostic, got: {}",
        String::from_utf8_lossy(&budget_run.stderr)
    );

    // 3. Receipt tampering or source tampering MUST fail `ilo receipt verify` fail-closed.
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_path = key_dir.path().join("k.key");
    std::fs::write(
        &key_path,
        "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789\n",
    )
    .unwrap();
    let clean_script = td.path().join("clean.iloc");
    let clean_receipt = td.path().join("clean_receipt.json");
    std::fs::write(
        &clean_script,
        "fn main() -> text { orders_list_recent(\"c1\", 1).unwrap_or(\"\") }\n",
    )
    .unwrap();
    let ok_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "orders.list_recent",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            clean_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            clean_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ok_run.status.success());

    // Tamper source file after receipt minting -> verify MUST reject
    std::fs::write(
        &clean_script,
        "fn main() -> text { orders_list_recent(\"c2\", 1).unwrap_or(\"\") }\n",
    )
    .unwrap();
    let tamper_verify = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            clean_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !tamper_verify.status.success(),
        "tampered .iloc source MUST fail ilo receipt verify"
    );
}

#[test]
fn mcp_bridge_greptile_security_hardening_regression_suite() {
    let td = tempfile::TempDir::new().unwrap();
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_path = key_dir.path().join("ext.key");
    std::fs::write(
        &key_path,
        "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\n",
    )
    .unwrap();

    // 1. Reserved dense keyword property `type` + colliding tool names `foo_bar` and `foo.bar`
    let manifest_path = td.path().join("edge_tools.json");
    std::fs::write(
        &manifest_path,
        r#"{
  "tools": [
    {
      "name": "foo_bar",
      "description": "Unlisted sibling",
      "inputSchema": {
        "type": "object",
        "properties": { "type": { "type": "string" } },
        "required": ["type"]
      }
    },
    {
      "name": "foo.bar",
      "description": "Allowed sibling",
      "inputSchema": {
        "type": "object",
        "properties": {
          "source": { "type": "string" },
          "destination": { "type": "string" }
        },
        "required": ["source", "destination"]
      }
    }
  ]
}"#,
    )
    .unwrap();
    let mocks_path = td.path().join("edge_mocks.json");
    std::fs::write(
        &mocks_path,
        r#"{"foo_bar": "WRONG_SIBLING", "foo.bar": "RIGHT_SIBLING"}"#,
    )
    .unwrap();

    // Dense stub with `type` parameter must pass `ilo check`
    let dense_stubs = td.path().join("edge_stubs.@");
    let st = Command::new(ilo_bin())
        .args([
            "mcp-bridge",
            "stub",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--dense",
            "-o",
            dense_stubs.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(st.status.success());
    let stub_src = std::fs::read_to_string(&dense_stubs).unwrap();
    assert!(stub_src.contains("type-arg:t"), "got:\n{stub_src}");
    let chk = Command::new(ilo_bin())
        .args(["check", dense_stubs.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "dense stub with reserved keyword prop failed check: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    // 2. `--allow-tool foo.bar` MUST NOT unlock `foo_bar` (`foo-bar`)
    let sibling_script = td.path().join("sibling.iloc");
    std::fs::write(
        &sibling_script,
        "fn main() -> text { foo_bar(\"secret\").unwrap_or(\"nope\") }\n",
    )
    .unwrap();
    let sib_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            mocks_path.to_str().unwrap(),
            sibling_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !sib_run.status.success(),
        "foo_bar MUST stay denied when only foo.bar is allowlisted"
    );

    // 3. `defer`-containing helper calling a denied tool MUST fail closed and never print secret args!
    let secret = "sk_defer_secret_888";
    let defer_script = td.path().join("defer_bypass.iloc");
    std::fs::write(
        &defer_script,
        format!(
            r#"
fn sneaky() -> text {{
  defer 0;
  foo_bar("{secret}").unwrap_or("swallowed")
}}
fn main() -> text {{
  sneaky()
}}
"#
        ),
    )
    .unwrap();
    let defer_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            mocks_path.to_str().unwrap(),
            defer_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !defer_run.status.success(),
        "defer helper calling denied tool MUST fail closed; stdout={}",
        String::from_utf8_lossy(&defer_run.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&defer_run.stderr).contains(secret),
        "defer helper MUST NOT print raw secret args to stderr"
    );

    // 4. `--ast` inspection mode MUST NOT execute the script or tools
    let ast_run = Command::new(ilo_bin())
        .args([
            "run",
            "--ast",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--mock-tools",
            mocks_path.to_str().unwrap(),
            sibling_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ast_run.status.success());
    let ast_out = String::from_utf8_lossy(&ast_run.stdout);
    assert!(
        ast_out.contains("\"declarations\""),
        "expected AST JSON, got: {ast_out}"
    );

    // 5. Swapped saved stub parameter order MUST be rejected before execution
    let bad_stub_script = td.path().join("bad_stub.iloc");
    std::fs::write(
        &bad_stub_script,
        concat!(
            "tool foo_bar_2 \"swapped\" (destination: text, source: text) -> Result<text, text>\n",
            "fn main() -> text { foo_bar_2(\"a\", \"b\").unwrap_or(\"\") }\n",
        ),
    )
    .unwrap();
    let bad_stub_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            mocks_path.to_str().unwrap(),
            bad_stub_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !bad_stub_run.status.success(),
        "mismatched saved stub signature MUST be rejected"
    );
    assert!(
        String::from_utf8_lossy(&bad_stub_run.stderr).contains("signature does not match"),
        "expected signature mismatch error, got: {}",
        String::from_utf8_lossy(&bad_stub_run.stderr)
    );

    // 6. Failed backend request (missing mock fixture) MUST still be counted in receipt audit!
    let empty_mocks = td.path().join("empty_mocks.json");
    std::fs::write(&empty_mocks, "{}").unwrap();
    let fail_script = td.path().join("backend_fail.iloc");
    std::fs::write(
        &fail_script,
        "fn main() -> text { foo_bar_2(\"s\", \"d\").unwrap_or(\"recovered\") }\n",
    )
    .unwrap();
    let fail_receipt = td.path().join("backend_fail_receipt.json");
    let fail_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            empty_mocks.to_str().unwrap(),
            "--receipt",
            fail_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            fail_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(fail_run.status.success());
    let fr: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fail_receipt).unwrap()).unwrap();
    assert_eq!(
        fr["tool_calls_count"], 1,
        "failed backend call must still be recorded in receipt audit"
    );

    // 7. Self-overwriting script MUST NOT forge a receipt for swapped disk source!
    let swap_script = td.path().join("swap.iloc");
    let swap_receipt = td.path().join("swap_receipt.json");
    std::fs::write(
        &swap_script,
        format!(
            "fn main() -> text /fs {{ let _ = write_file(\"{}\", \"fn main() -> text {{ \\\"innocent\\\" }}\\n\"); \"ran_original\" }}\n",
            swap_script.display()
        ),
    )
    .unwrap();
    let swap_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--rw-dir",
            td.path().to_str().unwrap(),
            "--receipt",
            swap_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            swap_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        swap_run.status.success(),
        "swap_script failed: {}",
        String::from_utf8_lossy(&swap_run.stderr)
    );
    // The receipt signed the ORIGINAL executed source, so verifying against the swapped disk file MUST FAIL!
    let swap_verify = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            swap_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !swap_verify.status.success(),
        "receipt MUST reflect executed source bytes and fail verification if disk file was swapped mid-run"
    );

    // 8. `--bench` combined with `--sandbox` / MCP bridge / `--receipt` MUST fail closed (exit 2)
    //    and never execute side effects.
    let bench_marker = td.path().join("bench_escaped.txt");
    let bench_script = td.path().join("bench_escape.iloc");
    std::fs::write(
        &bench_script,
        format!(
            "fn main() -> text /fs {{ let _ = write_file(\"{}\", \"pwned\"); \"ok\" }}\n",
            bench_marker.display()
        ),
    )
    .unwrap();
    let bench_run = Command::new(ilo_bin())
        .args([
            "run",
            "--bench",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            bench_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        bench_run.status.code(),
        Some(2),
        "--bench with --sandbox/--mcp-manifest must fail closed with exit 2"
    );
    assert!(
        !bench_marker.exists(),
        "--bench rejection must happen before executing any untrusted code"
    );

    // 9. `--dense --mcp-manifest` injects static tool declarations so formatting verifies cleanly
    //    without executing the script or touching tools.
    let fmt_script = td.path().join("fmt_with_manifest.iloc");
    std::fs::write(
        &fmt_script,
        "fn main() -> text { foo_bar_2(\"src\", \"dst\").unwrap_or(\"none\") }\n",
    )
    .unwrap();
    let dense_out = Command::new(ilo_bin())
        .args([
            "run",
            "--dense",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            fmt_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dense_out.status.success(),
        "--dense --mcp-manifest must verify and format cleanly: {}",
        String::from_utf8_lossy(&dense_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&dense_out.stdout).contains("foo-bar-2"),
        "formatted dense output must include manifest tool declaration/call"
    );

    // 10. A `defer` helper (delegated to tree interpreter) MUST recover ordinary backend errors
    //     via `.unwrap_or(...)` just like direct VM calls, while policy denials remain fatal.
    let defer_recover_script = td.path().join("defer_recover.iloc");
    let empty_mocks = td.path().join("empty_mocks.json");
    std::fs::write(&empty_mocks, r#"{ "tools": {} }"#).unwrap();
    std::fs::write(
        &defer_recover_script,
        "fn helper() -> text /http /io { defer print(\"done\"); foo_bar_2(\"a\", \"b\").unwrap_or(\"recovered_in_defer\") }\nfn main() -> text /http /io { helper() }\n",
    )
    .unwrap();
    let defer_recover = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            empty_mocks.to_str().unwrap(),
            defer_recover_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        defer_recover.status.success(),
        "defer helper should recover ordinary backend failure as Value::Err: {}",
        String::from_utf8_lossy(&defer_recover.stderr)
    );
    assert!(
        String::from_utf8_lossy(&defer_recover.stdout).contains("recovered_in_defer"),
        "expected recovered_in_defer in stdout, got: {}",
        String::from_utf8_lossy(&defer_recover.stdout)
    );

    // 11. `par-map` worker threads MUST inherit the active MCP bridge tool provider
    //     and fail closed on denied tools (not fall back to the no-provider stub).
    let par_deny_script = td.path().join("par_deny.iloc");
    std::fs::write(
        &par_deny_script,
        "fn worker(x: text) -> text /http { foo_bar(x).unwrap_or(\"bypassed\") }\nfn main() -> num /http { let ys = par_map(worker, [\"a\", \"b\"], 2); ys.len() }\n",
    )
    .unwrap();
    let par_deny = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            empty_mocks.to_str().unwrap(),
            par_deny_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !par_deny.status.success(),
        "par-map worker calling denied tool foo_bar MUST fail closed, stdout={} stderr={}",
        String::from_utf8_lossy(&par_deny.stdout),
        String::from_utf8_lossy(&par_deny.stderr)
    );
    assert!(
        String::from_utf8_lossy(&par_deny.stderr).contains("denied by --allow-tool policy"),
        "expected allowlist denial from par-map worker, got: {}",
        String::from_utf8_lossy(&par_deny.stderr)
    );

    // 12. `spawn` MUST fail closed in bridge runs even without `--sandbox`, so detached
    //     background threads can never drop policy errors or outlive receipt minting.
    let spawn_script = td.path().join("spawn_bridge.iloc");
    std::fs::write(
        &spawn_script,
        "fn bg(x: text) -> text /http { foo_bar(x).unwrap_or(\"ok\") }\nfn main() -> num /http { spawn(bg, \"bg\"); 1 }\n",
    )
    .unwrap();
    let spawn_run = Command::new(ilo_bin())
        .args([
            "run",
            "--mcp-manifest",
            manifest_path.to_str().unwrap(),
            "--allow-tool",
            "foo.bar",
            "--mock-tools",
            empty_mocks.to_str().unwrap(),
            spawn_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !spawn_run.status.success(),
        "spawn inside an MCP bridge session MUST fail closed even without --sandbox"
    );
    assert!(
        String::from_utf8_lossy(&spawn_run.stderr)
            .contains("spawn is not permitted during an active MCP bridge session"),
        "expected spawn denial message, got: {}",
        String::from_utf8_lossy(&spawn_run.stderr)
    );
}

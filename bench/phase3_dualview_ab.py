#!/usr/bin/env python3
"""Phase 3A — Controlled Kill-Gate A/B Benchmark: `ilo-clear` vs `.@` (`ilo-dense`) vs `Python`.

Runs the 10 frozen held-out tasks (4 gold-pack-v1 + 6 feat/ilo-bench) across all
3 untrained Spark reasoning models at $0 spend (`temp=0`, `retry_cap=2`):
  - spark1:8888 DeepSeek-V4.1-Flash-1214-Uncensored  (STRICTLY workers=1 sequential!)
  - spark3:8888 Qwen4-35B-FP8                         (workers=2)
  - spark4:8888 Inkling-2-Mini                        (workers=2)

Reports full 6-term token accounting (T1..T6 incl. thinking_tokens separated from
visible emitted code tokens), pass@1, final pass rate, wall-clock ms, and applies
the strict Phase 3 Hard Kill Gate:
  PASS ONLY IF pooled across all 3 untrained models:
    (1) ilo-clear T6 thinking tokens <= (ilo-dense T6 / 3.0)  [>= 3x reduction]
    AND
    (2) ilo-clear pass@1 >= 0.90 * Python pass@1              [>= 90% of Python pass@1]

Saves raw JSON to:
  /Users/dan/code/future-of-agents/research/ilo2-phase3-dualview-ab.json
"""

from __future__ import annotations

import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import tiktoken

ENC = tiktoken.get_encoding("cl100k_base")
REPO_ROOT = Path(__file__).resolve().parent.parent
ILO_BIN = Path(os.environ.get("ILO_BIN", str(REPO_ROOT / "target" / "release" / "ilo")))
TASKS_JSON = Path(
    os.environ.get(
        "ILO_BENCH_TASKS",
        str(REPO_ROOT.parent / "ilo-finetune" / "data" / "v26_9_clean" / "eval_tasks_10.json"),
    )
)
DENSE_SPEC = (REPO_ROOT / "compact-spec.md").read_text()
CLEAR_SPEC = (REPO_ROOT / "clear-spec.md").read_text()
OUT_JSON = Path(
    os.environ.get(
        "ILO_BENCH_OUT",
        str(REPO_ROOT / "bench" / "results" / "ilo2-phase3-dualview-ab.json"),
    )
)

MODELS = [
    {
        "name": "DeepSeek-V4.1-Flash-1214-Uncensored",
        "short": "dsv41",
        "url": "http://spark1.tail1af4ee.ts.net:8888/v1/chat/completions",
        "workers": 1,  # CRITICAL: never exceed 1 concurrent request on spark1!
    },
    {
        "name": "Qwen4-35B-FP8",
        "short": "qwen4",
        "url": "http://spark3.tail1af4ee.ts.net:8888/v1/chat/completions",
        "workers": 2,
    },
    {
        "name": "Inkling-2-Mini",
        "short": "inkling2",
        "url": "http://spark4.tail1af4ee.ts.net:8888/v1/chat/completions",
        "workers": 2,
    },
]

PYTHON_SYS = (
    "Write a standalone Python 3 script that prints the exact requested output. "
    "Output ONLY raw Python code, with no markdown fences and no explanation."
)

DENSE_SYS = (
    "Write a standalone ilo (.@) program that prints the exact requested output using `prnt`. "
    "Output ONLY raw ilo code, with no markdown fences and no explanation.\n\n"
    + DENSE_SPEC
)

CLEAR_SYS = (
    "Write a standalone ilo-clear (.iloc) program that prints the exact requested output using `print(...)`. "
    "Output ONLY raw ilo-clear code, with no markdown fences and no explanation.\n\n"
    + CLEAR_SPEC
)


def tok(text: str) -> int:
    return len(ENC.encode(text or ""))


def extract_code(text: str) -> str:
    # Strip any inline <think>...</think> block if a server didn't split reasoning_content
    cleaned = re.sub(r"<think>.*?</think>", "", text, flags=re.S).strip()
    m = re.search(r"```(?:python|py|ilo|iloc|rust|@)?\s*\n(.*?)```", cleaned, re.S)
    if m:
        return m.group(1).strip()
    lines = [l for l in cleaned.splitlines() if not l.strip().startswith("```")]
    return "\n".join(lines).strip()


def call_llm(url: str, model: str, messages: list[dict[str, str]], max_tokens: int = 3072) -> dict[str, Any]:
    body = {
        "model": model,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "messages": messages,
    }
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    for attempt in range(2):
        try:
            with urllib.request.urlopen(req, timeout=240) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            dt_ms = (time.perf_counter() - t0) * 1000.0
            msg = data["choices"][0]["message"]
            usage = data.get("usage", {})
            raw_content = msg.get("content") or ""
            reasoning_text = msg.get("reasoning_content") or msg.get("reasoning") or ""
            # Handle inline <think>...</think> if server put thinking in content
            inline_think = ""
            m_think = re.search(r"<think>(.*?)</think>", raw_content, flags=re.S)
            if m_think:
                inline_think = m_think.group(1)
            comp_details = usage.get("completion_tokens_details") or {}
            api_reasoning = comp_details.get("reasoning_tokens")
            if api_reasoning is not None and int(api_reasoning) > 0:
                thinking_toks = int(api_reasoning)
            elif reasoning_text:
                thinking_toks = tok(reasoning_text)
            elif inline_think:
                thinking_toks = tok(inline_think)
            else:
                thinking_toks = 0

            visible_content = re.sub(r"<think>.*?</think>", "", raw_content, flags=re.S).strip()
            emitted_toks = tok(visible_content)
            return {
                "ok": True,
                "content": visible_content,
                "prompt_tokens": int(usage.get("prompt_tokens", sum(tok(m["content"]) for m in messages))),
                "thinking_tokens": thinking_toks,
                "emitted_tokens": emitted_toks,
                "wall_ms": round(dt_ms, 2),
            }
        except Exception as e:
            if attempt == 0:
                time.sleep(2.0)
                continue
            return {
                "ok": False,
                "error": str(e)[:250],
                "content": "",
                "prompt_tokens": sum(tok(m["content"]) for m in messages),
                "thinking_tokens": 0,
                "emitted_tokens": 0,
                "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
    raise RuntimeError("unreachable")


def verify_and_run(arm: str, code: str, expected: str) -> tuple[bool, str, str]:
    suffix = ".py" if arm == "python" else (".iloc" if arm == "ilo-clear" else ".@")
    with tempfile.NamedTemporaryFile("w", suffix=suffix, delete=False) as f:
        f.write(code + "\n")
        path = f.name
    try:
        if arm == "python":
            if os.environ.get("ILO_BENCH_ALLOW_UNSAFE_PYTHON") != "1" and "--allow-unsafe-python" not in sys.argv:
                return (
                    False,
                    "python_disabled",
                    "python arm executes untrusted model code on host; pass --allow-unsafe-python (or ILO_BENCH_ALLOW_UNSAFE_PYTHON=1) inside an isolated container/VM to enable",
                )
            p = subprocess.run([sys.executable, path], capture_output=True, text=True, timeout=6)
            if p.returncode != 0:
                return False, "runtime_err", (p.stderr or p.stdout).strip()[:600]
            got = p.stdout.strip()
            if got == expected.strip():
                return True, "pass", ""
            return False, "wrong_output", f"Expected:\n{expected.strip()}\nGot:\n{got}"
        else:
            chk = subprocess.run(
                [str(ILO_BIN), "check", "--sandbox", "--max-steps", "500000", "--json", path],
                capture_output=True,
                text=True,
                timeout=6,
            )
            if chk.returncode != 0:
                raw = (chk.stdout + "\n" + chk.stderr).strip()
                # Surface errors first
                errs, other = [], []
                for ln in raw.splitlines():
                    ln = ln.strip()
                    if not ln:
                        continue
                    try:
                        o = json.loads(ln)
                        if o.get("severity") == "error":
                            errs.append(ln)
                        else:
                            other.append(ln)
                    except Exception:
                        other.append(ln)
                return False, "ilo_check", "\n".join(errs + other)[:650]
            p = subprocess.run(
                [str(ILO_BIN), "run", "--sandbox", "--max-steps", "500000", "--no-hints", path],
                capture_output=True,
                text=True,
                timeout=6,
            )
            if p.returncode != 0:
                return False, "ilo_run", (p.stderr or p.stdout).strip()[:650]
            got = p.stdout.strip()
            if got == expected.strip():
                return True, "pass", ""
            return False, "wrong_output", f"Expected:\n{expected.strip()}\nGot:\n{got}"
    except subprocess.TimeoutExpired:
        return False, "timeout", "execution timed out (>6s)"
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass


def eval_one(model_cfg: dict[str, Any], arm: str, sys_prompt: str, task: dict[str, Any], retry_cap: int = 2) -> dict[str, Any]:
    tid = task["id"]
    desc = task["description"]
    expected = task["expected_output"]

    t1_spec = tok(sys_prompt)
    t2_context = tok(desc)
    t3_tool_feedback = 0
    t4_retry_replay = 0
    t5_emitted = 0
    t6_thinking = 0
    wall_ms = 0.0

    messages = [
        {"role": "system", "content": sys_prompt},
        {"role": "user", "content": desc},
    ]

    attempts = []
    passed = False
    pass_at_1 = False

    last_fb_tokens = 0
    for att in range(retry_cap + 1):
        res = call_llm(model_cfg["url"], model_cfg["name"], messages)
        wall_ms += res["wall_ms"]
        t5_emitted += res["emitted_tokens"]
        t6_thinking += res["thinking_tokens"]
        if att > 0:
            t4_retry_replay += max(0, res["prompt_tokens"] - last_fb_tokens)

        code = extract_code(res["content"])
        if not res["ok"] or not code:
            ok, stage, err = False, "api_or_empty", res.get("error", "empty output")
        else:
            ok, stage, err = verify_and_run(arm, code, expected)

        attempts.append({
            "attempt": att + 1,
            "ok": ok,
            "stage": stage,
            "emitted_tokens": res["emitted_tokens"],
            "thinking_tokens": res["thinking_tokens"],
            "wall_ms": res["wall_ms"],
            "error_preview": err[:200],
        })

        if ok:
            passed = True
            if att == 0:
                pass_at_1 = True
            break

        if att < retry_cap:
            fb = f"Your previous code failed at `{stage}`:\n{err}\n\nFix the code and output ONLY raw corrected code."
            last_fb_tokens = tok(fb)
            t3_tool_feedback += last_fb_tokens
            messages.append({"role": "assistant", "content": code or "(empty)"})
            messages.append({"role": "user", "content": fb})

    six_term_cached = t1_spec + t2_context + t3_tool_feedback + t5_emitted + t6_thinking
    six_term_billed = t1_spec + t2_context + t3_tool_feedback + t4_retry_replay + t5_emitted + t6_thinking

    return {
        "model": model_cfg["name"],
        "arm": arm,
        "task_id": tid,
        "pass_at_1": pass_at_1,
        "passed": passed,
        "attempts_used": len(attempts),
        "T1_spec": t1_spec,
        "T2_context": t2_context,
        "T3_tool_feedback": t3_tool_feedback,
        "T4_retry_replay": t4_retry_replay,
        "T5_emitted": t5_emitted,
        "T6_thinking": t6_thinking,
        "six_term_cached": six_term_cached,
        "six_term_billed": six_term_billed,
        "wall_ms": round(wall_ms, 2),
        "attempts": attempts,
    }


def run_model_suite(model_cfg: dict[str, Any], tasks: list[dict[str, Any]]) -> list[dict[str, Any]]:
    arms = [
        ("python", PYTHON_SYS),
        ("ilo-dense", DENSE_SYS),
        ("ilo-clear", CLEAR_SYS),
    ]
    jobs = [(arm, sp, t) for arm, sp in arms for t in tasks]
    rows: list[dict[str, Any]] = []

    if model_cfg["workers"] <= 1:
        for arm, sp, t in jobs:
            r = eval_one(model_cfg, arm, sp, t)
            rows.append(r)
            print(
                f"[{model_cfg['short']:8s}] {arm:9s} {t['id']:20s} "
                f"p1={int(r['pass_at_1'])} pass={int(r['passed'])} att={r['attempts_used']} "
                f"T5={r['T5_emitted']:4d} T6={r['T6_thinking']:5d} {r['wall_ms']:7.0f}ms",
                flush=True,
            )
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=model_cfg["workers"]) as ex:
            futs = [ex.submit(eval_one, model_cfg, arm, sp, t) for arm, sp, t in jobs]
            for fut in concurrent.futures.as_completed(futs):
                r = fut.result()
                rows.append(r)
                print(
                    f"[{model_cfg['short']:8s}] {r['arm']:9s} {r['task_id']:20s} "
                    f"p1={int(r['pass_at_1'])} pass={int(r['passed'])} att={r['attempts_used']} "
                    f"T5={r['T5_emitted']:4d} T6={r['T6_thinking']:5d} {r['wall_ms']:7.0f}ms",
                    flush=True,
                )
    return rows


def aggregate(rows: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(rows)
    return {
        "n": n,
        "pass_at_1": sum(1 for r in rows if r["pass_at_1"]),
        "passed": sum(1 for r in rows if r["passed"]),
        "pass_at_1_rate": round(sum(1 for r in rows if r["pass_at_1"]) / max(n, 1), 4),
        "final_pass_rate": round(sum(1 for r in rows if r["passed"]) / max(n, 1), 4),
        "T1_spec_mean": round(sum(r["T1_spec"] for r in rows) / max(n, 1), 1),
        "T2_context_sum": sum(r["T2_context"] for r in rows),
        "T3_feedback_sum": sum(r["T3_tool_feedback"] for r in rows),
        "T4_retry_replay_sum": sum(r["T4_retry_replay"] for r in rows),
        "T5_emitted_sum": sum(r["T5_emitted"] for r in rows),
        "T6_thinking_sum": sum(r["T6_thinking"] for r in rows),
        "six_term_cached_sum": sum(r["six_term_cached"] for r in rows),
        "six_term_billed_sum": sum(r["six_term_billed"] for r in rows),
        "wall_ms_mean": round(sum(r["wall_ms"] for r in rows) / max(n, 1), 1),
    }


def main() -> None:
    tasks = json.loads(TASKS_JSON.read_text())
    print(
        f"Phase 3A Kill-Gate A/B: {len(tasks)} tasks × 3 arms × {len(MODELS)} untrained Spark models\n"
        f"Spec tokens (cl100k_base): python={tok(PYTHON_SYS)}, ilo-dense={tok(DENSE_SYS)}, ilo-clear={tok(CLEAR_SYS)}",
        flush=True,
    )

    all_rows: list[dict[str, Any]] = []
    # Run the 3 distinct Spark nodes in parallel (each node respects its own worker cap: spark1=1, spark3=2, spark4=2)
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(MODELS)) as ex:
        futs = [ex.submit(run_model_suite, m, tasks) for m in MODELS]
        for fut in concurrent.futures.as_completed(futs):
            all_rows.extend(fut.result())

    per_model: dict[str, dict[str, Any]] = {}
    for m in MODELS:
        mn = m["name"]
        per_model[mn] = {
            arm: aggregate([r for r in all_rows if r["model"] == mn and r["arm"] == arm])
            for arm in ("python", "ilo-dense", "ilo-clear")
        }

    pooled = {
        arm: aggregate([r for r in all_rows if r["arm"] == arm])
        for arm in ("python", "ilo-dense", "ilo-clear")
    }

    dense_t6 = pooled["ilo-dense"]["T6_thinking_sum"]
    clear_t6 = pooled["ilo-clear"]["T6_thinking_sum"]
    py_p1 = pooled["python"]["pass_at_1"]
    clear_p1 = pooled["ilo-clear"]["pass_at_1"]

    python_enabled = (
        os.environ.get("ILO_BENCH_ALLOW_UNSAFE_PYTHON") == "1"
        or "--allow-unsafe-python" in sys.argv
    )
    raw_t6_ratio = dense_t6 / max(clear_t6, 1)
    raw_p1_ratio = (clear_p1 / py_p1) if (python_enabled and py_p1 > 0) else 0.0
    t6_reduction_x = round(raw_t6_ratio, 3)
    pass1_vs_python_ratio = round(raw_p1_ratio, 4)
    gate_t6_ok = clear_t6 > 0 and dense_t6 >= 3 * clear_t6
    gate_p1_ok = python_enabled and py_p1 > 0 and (clear_p1 * 100 >= 90 * py_p1)
    kill_gate_passed = gate_t6_ok and gate_p1_ok
    verdict = (
        "INCOMPLETE_PYTHON_ARM_DISABLED"
        if not python_enabled
        else ("MERGE_ILO_CLEAR" if kill_gate_passed else "KILL_AND_KEEP_ISOLATED_ON_EXP_BRANCH")
    )

    report = {
        "date": "2026-12-20",
        "spend_usd": 0.0,
        "spec_tokens_cl100k": {
            "python": tok(PYTHON_SYS),
            "ilo_dense": tok(DENSE_SYS),
            "ilo_clear": tok(CLEAR_SYS),
        },
        "models": MODELS,
        "pooled": pooled,
        "per_model": per_model,
        "kill_gate": {
            "rule_t6_reduction_required_x": 3.0,
            "rule_pass1_ratio_vs_python_required": 0.90,
            "measured_t6_reduction_vs_dense_x": t6_reduction_x,
            "measured_clear_pass1_vs_python_ratio": pass1_vs_python_ratio,
            "gate_t6_passed": gate_t6_ok,
            "gate_pass1_passed": gate_p1_ok,
            "kill_gate_passed": kill_gate_passed,
            "verdict": verdict,
        },
        "rows": sorted(all_rows, key=lambda r: (r["model"], r["arm"], r["task_id"])),
    }

    OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps(report, indent=2) + "\n")
    print("\n=== PHASE 3A POOLED & KILL-GATE VERDICT ===")
    print(json.dumps({"pooled": pooled, "kill_gate": report["kill_gate"]}, indent=2))


if __name__ == "__main__":
    main()

// iloBench v2 runner: 6 real-world domains x 15 language adapters x multi-model (agy + local OpenAI-compatible endpoints)
// Includes zero-prompt vs minimal-prompt vs full ai.txt ablation for ilo.
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { TASKS } from "./tasks.mjs";
import { LANGUAGES, detectAvailableLanguages, evaluateCandidate, which } from "./languages.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../..");
const RESULTS_DIR = path.join(REPO, "bench/results/ilobench_v2");
const ILO = which(process.env.ILO_BIN || "ilo") || (process.env.ILO_BIN || "ilo");
const AGY = which(process.env.AGY_BIN || "agy") || (process.env.AGY_BIN || "agy");
const ALLOW_UNSAFE_HOST_EXEC =
  process.env.ILOBENCH_ALLOW_UNSAFE_HOST_EXEC === "1" ||
  process.argv.includes("--allow-unsafe-host-exec");

const MINIMAL_ILO_PRIMER = `ilo 2.0.0 quick reference:
- Function: name a:n b:t>t;body (semicolon-separated, last expr returns, early return: ret val). Types: n t b L T M K V R T E O T.
- Binding: x=expr (never =x expr). Append: xs=+=xs v. Comment: --.
- Prefix ops: +a b -a b *a b /a b //a b (floor div) >a b >=a b <a b <=a b =a b !=a b & c1 c2 | c1 c2 !b.
- Control: cond {ret v} (guard), ?h cond a b (ternary), @x xs{body} (foreach), @i 0..n{body} (range), wh cond{body}, ?x{"a":1;~v:v;^e:0;_:2}.
- Stdin/stdout: s=default-on-err rdin ""; lines=default-on-err rdinl []; prnt x; fmt2 x 2.
- Builtins: spl cat trm lwr upr rgxsub has len at slc take drop srt rev sum avg map flt fld num str mod abs flr cel min max mget mset mkeys.
- Identifiers: lowercase + hyphens only (no underscores/capitals).`;

const MINIMAL_ILO_CLEAR_PRIMER = `ilo-clear (.iloc) for ilo 2.0.0:
- fn name(a: num, b: text) -> text { ... }  (snake_case names). Types: num, text, bool, List<T>, Map<K, V>, Result<T, E>, Option<T>.
- let x = expr;  xs = (xs += item);  if (cond) { return v; }  (if c { a } else { b })  while (c) { ... }  for x in xs { ... }  for i in 0..n { ... }
- match r { Ok(v) => { ... } Err(e) => { ... } }
- Ops: + - * / == != < <= > >= && || !  (// starts a line comment; use floor_num(a / b) for floor div and mod(a, b) for remainder).
- Stdin/stdout: let s = unwrap_or(rdin(), ""); let lines = unwrap_or(rdinl(), []); print(x); fmt2(x, 2).
- Builtins: split join trim lower upper regex_sub contains len at slice take drop sort reverse sum avg map filter fold parse_num to_str mod abs floor_num ceil_num min max.`;

const MODELS = {
  spark1_nemochonk: {
    kind: "http",
    endpoint: process.env.SPARK1_ENDPOINT || "http://localhost:8888/v1/chat/completions",
    model: process.env.SPARK1_MODEL || "NemoChonk-Flash-422B-FITQ2-3.5bpw",
    label: "NemoChonk-422B (spark1)",
  },
  spark3_qwen4: {
    kind: "http",
    endpoint: process.env.SPARK3_ENDPOINT || "http://localhost:8889/v1/chat/completions",
    model: process.env.SPARK3_MODEL || "Qwen4-35B-FP8",
    label: "Qwen4-35B (spark3)",
  },
  agy_helium: {
    kind: "agy",
    model: "Gemini Helium (Medium)",
    label: "Gemini Helium (agy)",
  },
  agy_hydrogen: {
    kind: "agy",
    model: "Gemini Hydrogen (Medium)",
    label: "Gemini Hydrogen (agy)",
  },
};

function parseJsonReply(text) {
  if (!text) return null;
  const fence = text.match(/```(?:json)?\s*([\s\S]*?)```/i);
  const body = fence ? fence[1] : text;
  const start = body.indexOf("{");
  const end = body.lastIndexOf("}");
  if (start === -1 || end === -1 || end <= start) return null;
  try {
    return JSON.parse(body.slice(start, end + 1));
  } catch {
    return null;
  }
}

function parsePositiveIntEnv(name, fallback) {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return fallback;
  const n = Number.parseInt(raw, 10);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

async function callModel(modelKey, messages, { maxTokens = parsePositiveIntEnv("MAX_TOKENS", 3000), seed = 42, timeoutMs = 150000 } = {}) {
  const m = MODELS[modelKey];
  if (!m) throw new Error(`unknown model ${modelKey}`);
  const t0 = performance.now();
  if (m.kind === "agy") {
    const prompt = "Do NOT call any tools or read any files. Answer directly from the prompt below.\n\n"
      + messages.map((msg) => `[${msg.role.toUpperCase()}]\n${msg.content}`).join("\n\n");
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "ilobench2-agy-"));
    try {
      const r = spawnSync(AGY, [
        "--output-format", "json",
        "--disable-slash-commands",
        "--json-schema", '{"type":"object","properties":{"code":{"type":"string"}},"required":["code"]}',
        "--model", m.model,
        `-p=${prompt}`,
      ], { cwd: tmpDir, encoding: "utf8", timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024 });
      if (r.error) throw r.error;
      if (r.status !== 0) throw new Error(`agy exit ${r.status}: ${(r.stderr || r.stdout || "").slice(0, 300)}`);
      const data = JSON.parse(String(r.stdout || "{}").trim());
      const u = data.usage || {};
      const pt = Number(u.input_tokens || 0);
      const ct = Number(u.output_tokens || 0);
      const rt = Number(u.thinking_tokens || 0);
      const content = data.structured_output && typeof data.structured_output.code === "string"
        ? JSON.stringify(data.structured_output)
        : String(data.response || "").trim();
      return {
        content,
        usage: { prompt: pt, completion: ct, reasoning: rt, emitted: Math.max(0, ct - rt), total: pt + ct },
        wallMs: performance.now() - t0,
      };
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  }
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const res = await fetch(m.endpoint, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model: m.model, messages, max_tokens: maxTokens, temperature: 0, seed }),
      signal: ctrl.signal,
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}: ${(await res.text()).slice(0, 300)}`);
    const data = await res.json();
    const msg = data.choices?.[0]?.message ?? {};
    const u = data.usage ?? {};
    const pt = Number(u.prompt_tokens || 0);
    const ct = Number(u.completion_tokens || 0);
    const rt = Number(u.completion_tokens_details?.reasoning_tokens || 0);
    return {
      content: String(msg.content || "").trim(),
      usage: { prompt: pt, completion: ct, reasoning: rt, emitted: Math.max(0, ct - rt), total: pt + ct },
      wallMs: performance.now() - t0,
    };
  } finally {
    clearTimeout(timer);
  }
}

export function hydrateTasks() {
  // Populate dynamic expected outputs (e.g. voxel_car_mini) from the checked-in Python reference
  // oracle in tasks.mjs (trusted local code, never model output) and verify all cases cleanly.
  const out = [];
  for (const t of TASKS) {
    const hydrated = structuredClone(t);
    for (const group of [hydrated.visible, hydrated.reuse]) {
      for (const tc of group) {
        const r = evaluateCandidate(
          "python",
          hydrated.pythonRef,
          [{ stdin: tc.stdin, expected: "" }],
          { benchRuns: 0, allowUnsafeHostExec: true },
        );
        const actual = r.cases[0]?.actual;
        if (!r.static_ok || !actual || actual.startsWith("ERR:")) {
          throw new Error(`Oracle failed for ${t.id}: ${actual || r.diagnostic}`);
        }
        if (tc.expected === null) {
          tc.expected = actual;
        } else if (tc.expected !== actual) {
          throw new Error(`Oracle mismatch for ${t.id}:\nexpected:\n${tc.expected}\nactual:\n${actual}`);
        }
      }
    }
    out.push(hydrated);
  }
  return out;
}

function buildSystemPrompt(langKey, promptMode, fullIloPrimer, fullClearPrimer) {
  const cfg = LANGUAGES[langKey];
  const lines = [
    `You are an expert programmer writing a standalone ${cfg.label} program.`,
    cfg.promptHint,
    `Reply with JSON only: {"code": "<complete runnable source code>"}. No markdown fences outside JSON, no explanations.`,
  ];
  if (langKey === "ilo") {
    if (promptMode === "minimal") lines.push(MINIMAL_ILO_PRIMER);
    else if (promptMode === "full") lines.push(fullIloPrimer);
    // promptMode === "zero": intentionally add NO ilo syntax primer!
  } else if (langKey === "ilo_clear") {
    if (promptMode === "minimal") lines.push(MINIMAL_ILO_CLEAR_PRIMER);
    else if (promptMode === "full") lines.push(fullClearPrimer);
  }
  return lines.join("\n\n");
}

function countApproxTokens(code) {
  // Deterministic whitespace/symbol approximation if tiktoken isn't invoked inline;
  // exact o200k_base / cl100k_base counts are computed by `node bench/ilobench_v2/reproduce.mjs tokens <jsonl>`.
  return code ? Math.max(1, Math.ceil(code.length / 4)) : 0;
}

async function runJob({ task, langKey, modelKey, promptMode, fullIloPrimer, fullClearPrimer, maxRepairs = 2, seed = 42 }) {
  const messages = [
    { role: "system", content: buildSystemPrompt(langKey, promptMode, fullIloPrimer, fullClearPrimer) },
    { role: "user", content: `${task.spec}\n\nReply with JSON only: {"code":"<complete program>"}.` },
  ];
  let totalPrompt = 0, totalComp = 0, totalReason = 0, totalEmit = 0, totalWallMs = 0;
  let code = null, visibleEval = null, reuseEval = null, firstPassVisible = false, repeatStop = false;
  let repairs = 0, error = null;
  const seen = new Set();

  for (let round = 0; round <= maxRepairs; round++) {
    let resp;
    try {
      resp = await callModel(modelKey, messages, { seed });
    } catch (e) {
      error = String(e.message || e);
      break;
    }
    totalPrompt += resp.usage.prompt;
    totalComp += resp.usage.completion;
    totalReason += resp.usage.reasoning;
    totalEmit += resp.usage.emitted;
    totalWallMs += resp.wallMs;
    if (round > 0) repairs++;

    const parsed = parseJsonReply(resp.content);
    const cand = parsed && typeof parsed.code === "string" ? parsed.code : null;
    if (!cand) {
      if (round < maxRepairs) {
        messages.push(
          { role: "assistant", content: resp.content },
          { role: "user", content: `Your response was not valid JSON with a "code" string. Reply with JSON only: {"code":"<complete program>"}.` },
        );
        continue;
      }
      error = "invalid_json_reply";
      break;
    }
    const norm = cand.trim();
    if (seen.has(norm) && visibleEval) {
      repeatStop = true;
      break;
    }
    seen.add(norm);
    code = cand;
    visibleEval = evaluateCandidate(langKey, code, task.visible, {
      benchRuns: 5,
      allowUnsafeHostExec: ALLOW_UNSAFE_HOST_EXEC,
    });
    if (visibleEval.error === "unsafe_host_exec_disabled") {
      error = visibleEval.error;
      break;
    }
    if (round === 0 && visibleEval.passed) firstPassVisible = true;
    if (visibleEval.passed || round === maxRepairs) break;

    const failedCases = (visibleEval.cases || [])
      .map((c, idx) => (!c.ok ? { case: idx, actual: c.actual.slice(0, 400) } : null))
      .filter(Boolean);
    messages.push(
      { role: "assistant", content: resp.content },
      {
        role: "user",
        content: JSON.stringify({
          instruction: "Fix the program using the diagnostics/failures below (expected outputs intentionally omitted). Reply with JSON only: {\"code\":\"<complete revised program>\"}.",
          static_ok: visibleEval.static_ok,
          diagnostic: (visibleEval.diagnostic || "").slice(0, 1200),
          failed_visible_cases: failedCases,
        }),
      },
    );
  }

  if (code && visibleEval?.static_ok && !error) {
    reuseEval = evaluateCandidate(langKey, code, task.reuse, {
      benchRuns: 0,
      allowUnsafeHostExec: ALLOW_UNSAFE_HOST_EXEC,
    });
  }
  const verified = Boolean(!error && visibleEval?.passed && reuseEval?.passed);
  const firstPass = Boolean(verified && firstPassVisible);
  const nonEmptyLines = code ? code.split("\n").filter((l) => l.trim().length > 0).length : 0;
  return {
    task_id: task.id,
    domain: task.domain,
    language: langKey,
    model: modelKey,
    prompt_mode: promptMode,
    verified,
    first_pass: firstPass,
    first_pass_visible: firstPassVisible,
    visible_ok: Boolean(visibleEval?.passed),
    reuse_ok: Boolean(reuseEval?.passed),
    static_ok: Boolean(visibleEval?.static_ok),
    repairs,
    repeat_stop: repeatStop,
    compile_ms: visibleEval?.compile_ms ?? null,
    exec_median_ms: visibleEval?.exec_median_ms ?? null,
    source_chars: code?.length ?? 0,
    source_lines: nonEmptyLines,
    source_approx_tokens: countApproxTokens(code),
    tokens: {
      prompt: totalPrompt,
      completion: totalComp,
      reasoning: totalReason,
      emitted: totalEmit,
      total: totalPrompt + totalComp,
    },
    wall_ms: Math.round(totalWallMs),
    error,
    code,
  };
}

async function pool(items, concurrency, fn) {
  const out = new Array(items.length);
  let idx = 0;
  async function worker() {
    while (true) {
      const i = idx++;
      if (i >= items.length) return;
      out[i] = await fn(items[i], i);
    }
  }
  await Promise.all(Array.from({ length: Math.min(concurrency, items.length) }, worker));
  return out;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const cmd = process.argv.slice(2).find((a) => !a.startsWith("-")) || "self-test";
  const tasks = hydrateTasks();
  const avail = detectAvailableLanguages();

  if (cmd === "self-test") {
    console.log(JSON.stringify({ ok: true, tasks: tasks.map((t) => t.id), available_languages: avail }, null, 2));
  } else if (cmd === "run" || cmd === "ablation") {
    fs.mkdirSync(RESULTS_DIR, { recursive: true });
    const runName = process.env.RUN_NAME || (cmd === "ablation" ? "ablation" : "matrix");
    const modelKeys = (process.env.MODELS || "spark1_nemochonk,spark3_qwen4,agy_helium").split(",").filter(Boolean);
    const taskFilter = process.env.TASKS ? new Set(process.env.TASKS.split(",")) : null;
    const selectedTasks = taskFilter ? tasks.filter((t) => taskFilter.has(t.id)) : tasks;
    const concurrency = Number(process.env.CONCURRENCY || 3);

    const jobs = [];
    if (cmd === "ablation") {
      const promptModes = (process.env.PROMPT_MODES || "zero,minimal,full").split(",").filter(Boolean);
      const langs = (process.env.LANGUAGES || "ilo,ilo_clear").split(",").filter(Boolean);
      for (const modelKey of modelKeys) {
        for (const langKey of langs) {
          if (!avail[langKey]) {
            console.log(`[SKIP] ${langKey} (toolchain not installed)`);
            continue;
          }
          if (!LANGUAGES[langKey]?.sandboxed && !ALLOW_UNSAFE_HOST_EXEC) {
            console.log(`[SKIP] ${langKey} (untrusted host exec disabled; pass --allow-unsafe-host-exec inside an isolated container/VM)`);
            continue;
          }
          for (const promptMode of promptModes) {
            for (const task of selectedTasks) {
              jobs.push({ task, langKey, modelKey, promptMode });
            }
          }
        }
      }
    } else {
      const langKeys = (process.env.LANGUAGES || "ilo,ilo_clear,python,ruby,javascript,typescript,php,bash,zig,go,rust").split(",").filter(Boolean);
      const promptMode = process.env.PROMPT_MODE || "full";
      for (const modelKey of modelKeys) {
        for (const langKey of langKeys) {
          if (!avail[langKey]) {
            console.log(`[SKIP] ${langKey} (toolchain not installed)`);
            continue;
          }
          if (!LANGUAGES[langKey]?.sandboxed && !ALLOW_UNSAFE_HOST_EXEC) {
            console.log(`[SKIP] ${langKey} (untrusted host exec disabled; pass --allow-unsafe-host-exec inside an isolated container/VM)`);
            continue;
          }
          for (const task of selectedTasks) {
            jobs.push({ task, langKey, modelKey, promptMode });
          }
        }
      }
    }

    // Lazily load ilo primers ONLY when at least one queued job actually needs them in full mode.
    const needsFullIlo = jobs.some((j) => j.langKey === "ilo" && j.promptMode === "full");
    const needsFullClear = jobs.some((j) => j.langKey === "ilo_clear" && j.promptMode === "full");
    const fullIloPrimer = needsFullIlo ? execFileSync(ILO, ["-ai"], { encoding: "utf8" }) : "";
    const fullClearPrimer = needsFullClear ? execFileSync(ILO, ["-ai", "--clear"], { encoding: "utf8" }) : "";

    const outJsonl = path.join(RESULTS_DIR, `${runName}.jsonl`);
    fs.writeFileSync(outJsonl, "");
    const records = await pool(jobs, concurrency, async (job) => {
      const rec = await runJob({ ...job, fullIloPrimer, fullClearPrimer });
      fs.appendFileSync(outJsonl, JSON.stringify(rec) + "\n");
      console.log(`[v2] ${rec.model} | ${rec.language} (${rec.prompt_mode}) | ${rec.task_id} => verified=${rec.verified} first=${rec.first_pass} repairs=${rec.repairs} exec=${rec.exec_median_ms}ms chars=${rec.source_chars} emit_tok=${rec.tokens.emitted} reason_tok=${rec.tokens.reasoning}`);
      return rec;
    });

    const outSummary = path.join(RESULTS_DIR, `${runName}_summary.json`);
    fs.writeFileSync(outSummary, JSON.stringify({ run: runName, available_languages: avail, records_count: records.length, records: records.map(({ code, ...rest }) => rest) }, null, 2) + "\n");
    console.log(`Saved ${records.length} records to ${outJsonl}`);
  } else {
    throw new Error(`Unknown command: ${cmd}. Use self-test, run, or ablation.`);
  }
}

# ilo-clear Compact Reference (<= 1,500 tokens)

`ilo-clear` compiles 1:1 to canonical `ilo` AST (VM, JIT, Cranelift AOT).

## Functions, Types, Effects & Contracts
- `fn name(a: num, b: text) -> num { ... }` (last expr returns, or `return expr;`). Bare statements auto-wrap in `fn main()`.
- Types: `num` (f64), `text`, `bool`, `any`, `List<T>`, `Map<K, V>`, `Result<O, E>`, `Option<T>`.
- Records: `record item { id: num, label: text }`, construct `item { id: 1, label: "a" }`, field `x.label`, safe `x.?label`, update `x with { id: 2 }`.
- Enums: `enum shape { circle(num), empty }`. Effects (after return type): `/io`, `/fs`, `/http`, `/net`, `/time`, `/rand`.
- Contracts: `requires x > 0 ensures ret >= 0`. Comments: `//` or `--`. Identifiers: lowercase `snake_case`.

## Operators, Coalescing & Control Flow
- Precedence: `||`, `&&`, `== != < <= > >=`, `+ -`, `* / %`, unary `! -`, coalesce `expr ?? def` (works on BOTH `Option` and `Result` calls like `rdinl() ?? []`, `s.parse_num() ?? 0`, `m.get(k) ?? 0`; for `Result` vars use `r.unwrap_or(def)`). Note: `//` is a comment (use `floor(a / b)` and `mod(a, b)`).
- Vars: `let x = 10;`, rebind `x = x + 1;`, list append `xs += item;`.
- Control: `if c { ... } else if c2 { ... } else { ... }`, ternary `if c { a } else { b }`, `for x in xs { ... }`, `for i in 0..n { ... }`, `for i in 0..n by 2 { ... }`, `while c { ... }`, `break;`, `continue;`.
- Match: `match v { Ok(x) => { x }, Err(e) => { 0 }, "a" | "b" => { 1 }, _ => { 2 } }`.
- Result: `Ok(v)`, `Err(msg)`, `call!(args)` (propagate), `call!!(args)` (panic), `r.unwrap_or(def)`.
- Lambdas: `|x| x * 2`, `|acc, x| acc + x` (auto-capture outer vars).

## Pipelines & Builtins (method or free-call)
- **I/O:** `main()` auto-prints its return value (return final `text` directly WITHOUT `print`). `print(x)`, `format("x={} y={:.2f}", a, b)`, `fmt2(x, dp)`, `x.to_str()`, `s.parse_num()` -> `Result<num, text>`, `rdin()`, `rdinl()`.
- **Strings:** `s.trim()`, `s.split(sep)`, `s.upper()`, `s.lower()`, `s.replace(old, new)`, `s.starts_with(pre)`, `s.contains(sub)`, `s.len()`, `s.slice(a, b)` (`-1`=end), `s.chars()`, `regex_sub(pat, repl, s)`.
- **Lists:** `[1, 2]`, `xs[i]`, `range(a, b)`, `xs.len()`, `xs.filter(|x| ...)`, `xs.map(|x| ...)`, `xs.fold(init, |acc, x| ...)`, `xs.sort()`, `xs.rsort()`, `xs.sort_by(|x| key)` (**stable**: chain `.sort_by(|x| x.name).sort_by(|x| -x.score)` for multi-key sort!), `xs.group_by(|x| k)`, `xs.reverse()`, `xs.unique()`, `xs.flat()`, `xs.sum()`, `xs.avg()`, `xs.take(n)`, `xs.drop(n)`, `xs.slice(a, b)`, `xs.join(sep)`, `xs.contains(v)`, `zip(a, b)`.
- **Maps:** `map_new()`, `m = m.set(k, v);` (immutable — rebind `m`), `m.get(k)`, `m.get_or(k, def)`, `m.has(k)`, `m.del(k)`, `m.keys()`, `m.vals()`, `m.pairs()`.
- **JSON / Math / FS:** `json_parse(s)`, `json_list(s)`, `json_path(s, "a.0")`, `json_keys(s, "")`; `abs`, `min`, `max`, `mod`, `floor`, `ceil`, `round(x, n)`, `clamp`, `within`, `pow`, `sqrt`, `math_pi`, `math_tau`, `math_e`; `read_file`, `read_lines`, `write_file`, `env_get`, `env_or`.

## Example
```iloc
fn main() -> text /io {
  let lines = (rdinl() ?? []).map(|l| l.trim()).filter(|l| l.len() > 0);
  let totals = map_new();
  for line in lines {
    let cols = line.split(",");
    let key = cols[0].trim();
    let val = cols[1].trim().parse_num() ?? 0;
    totals = totals.set(key, totals.get_or(key, 0) + val);
  }
  totals.keys()
    .sort()
    .sort_by(|k| -totals.get_or(k, 0))
    .map(|k| format("{}={:.2f}", k, totals.get_or(k, 0)))
    .join("\n")
}
```

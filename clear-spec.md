# ilo-clear Compact Reference (<= 1,500 tokens)

`ilo-clear` is a high-prior, zero-alias surface syntax that compiles 1:1 to canonical `ilo` AST and executes on the `ilo` bytecode VM.

## Functions, Types, Effects & Contracts
- Function: `fn name(a: num, b: text) -> num { ... }` (last expression is the return value, or `return expr;`).
- Script mode: bare top-level statements auto-wrap in `fn main()`.
- Types: `num` (f64), `text` (string), `bool`, `any`, `List<T>`, `Map<K, V>`, `Result<O, E>`, `Option<T>`.
- Records: `record item { id: num, label: text }` constructed as `item { id: 1, label: "a" }`, field access `x.label`, safe `x.?label`, update `x with { id: 2 }`.
- Enums: `enum shape { circle(num), empty }`.
- Effects (optional, after return type): `/io`, `/fs`, `/http`, `/net`, `/time`, `/rand`.
- Contracts: `requires x > 0 ensures ret >= 0`.
- Comments: `// ...` or `-- ...`. Identifiers use lowercase `snake_case`.

## Operators & Control Flow
- Standard infix precedence: `||`, `&&`, `== != < <= > >=`, `+ -`, `* / %`, unary `! -`, nil-coalesce `opt ?? default`. Note: `//` starts a comment (for integer floor division use `floor_num(a / b)`). No bitwise operators (`mod(a, b)` + `floor_num(a / b)` instead).
- Variables: `let x = 10;` and rebind `x = x + 1;`. List append: `xs += item;` (appends & rebinds `xs`).
- If / else: `if cond { ... } else if cond2 { ... } else { ... }`. Expression ternary: `if cond { a } else { b }`.
- Loops: `for x in xs { ... }`, `for i in 0..n { ... }`, `for i in 0..n by 2 { ... }`, `while cond { ... }`, `break;`, `continue;`.
- Match (statement or expression):
  `match val { Ok(v) => { v }, Err(e) => { 0 }, "a" | "b" => { 1 }, _ => { 2 } }`
- Result/Option: `Ok(v)`, `Err(msg)`. Unwrap with `fn_call!(args)` (propagate `Err`/`nil`), `fn_call!!(args)` (panic), or `unwrap_or(res, fallback)` for `Result`, `opt ?? fallback` for `Option`.
- Lambdas: `|x| x * 2` or `|acc, x| acc + x` (closures capture outer bindings automatically).

## Canonical Builtins (single name per operation, no aliases)
- I/O & format: `ilo` auto-prints `main()`'s return value (return the final text directly from `main()` WITHOUT also calling `print(out)`, or stdout will print twice). Builtins: `print(x)`, `format("x={} y={:.2f}", a, b)`, `fmt2(x, decimals)`, `to_str(x)`, `parse_num(s)` -> `Result<num, text>`, `rdin()` -> `Result<text, text>` (all stdin), `rdinl()` -> `Result<List<text>, text>` (stdin lines).
- Strings: `split(s, sep)`, `join(xs, sep)`, `trim(s)`, `upper(s)`, `lower(s)`, `contains(s, sub)`, `len(s)`, `slice(s, start, end)` (end `-1` = to end), `regex_sub(pat, repl, s)` (or `join(split(s, old), new)` for literal replace).
- Lists: `[1, 2, 3]`, `len(xs)`, `xs[i]` or `at(xs, i)` (negative from end), `range(start, end)`, `map(|x| ..., xs)`, `filter(|x| ..., xs)`, `fold(|acc, x| ..., xs, init)`, `sum(xs)`, `sort(xs)`, `rsort(xs)`, `reverse(xs)`, `unique(xs)`, `take(n, xs)`, `slice(xs, a, b)`, `zip(xs, ys)`, `flat_list(xss)`, `avg_list(xs)`.
- Maps: `map_new()`, `map_set(m, k, v)` (returns updated map — rebind `m = map_set(m, k, v);`), `map_get(m, k)` -> `Option<V>`, `map_get_or(m, k, def)`, `map_has(m, k)`, `map_del(m, k)`, `map_keys(m)`, `map_vals(m)`, `map_pairs(m)`.
- JSON: `json_parse(s)`, `json_list(s)`, `json_path(s, "a.b.0")`, `json_keys(s, "")`.
- Math: `abs(x)`, `min(a, b)`, `max(a, b)`, `mod(a, b)`, `floor_num(x)`, `ceil_num(x)`, `round_dp(x, n)`, `clamp(x, lo, hi)`, `within(v, lo, hi)`, `pow(b, e)`, `sqrt(x)`, constants `math_pi`, `math_tau`, `math_e`.
- Files & env: `read_file(p)`, `read_lines(p)`, `write_file(p, s)`, `env_get(k)`, `env_or(k, def)`.

## Example
```iloc
fn classify(lines: List<text>) -> text {
  let totals = map_new();
  for line in lines {
    let clean = trim(line);
    if len(clean) > 0 {
      let cols = split(clean, ",");
      let key = trim(cols[0]);
      let val = unwrap_or(parse_num(trim(cols[1])), 0);
      let prev = map_get_or(totals, key, 0);
      totals = map_set(totals, key, prev + val);
    }
  }
  let parts = [];
  for k in sort(map_keys(totals)) {
    parts += format("{}={:.2f}", k, map_get_or(totals, k, 0));
  }
  join(parts, ",")
}

fn main() -> text /io {
  classify(["east,10.5", "west,4", "east,2.5"])
}
```

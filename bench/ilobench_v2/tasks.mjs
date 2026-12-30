// iloBench v2: 6 real-world agent-script domains with deterministic CLI contracts.
// Every program reads input from stdin and writes exact canonical output to stdout.
// Reference implementations are for offline self-test only and NEVER enter prompts.

export const TASKS = [
  {
    id: "finance_invoice",
    domain: "finance/pricing",
    spec: `Read invoice lines from stdin (one per line, ignoring blank lines).
Each line is CSV: qty,unit_cents,tier,tax_bps
- qty: positive integer quantity
- unit_cents: non-negative integer unit price in cents
- tier: "std" (0% discount), "pro" (10% discount when qty >= 10 else 0%), or "ent" (20% discount when qty >= 5 else 5%)
- tax_bps: integer basis points (e.g. 2000 = 20.00%, 825 = 8.25%)

For each line:
1. gross = qty * unit_cents
2. discount = floor((gross * discount_pct) / 100)  (integer truncation toward zero for non-negative integers)
3. net = gross - discount
4. tax = (net * tax_bps + 5000) // 10000  (integer half-up rounding in cents)
5. line_total = net + tax

Output exactly three lines to stdout:
SUBTOTAL=<sum of net across all lines>
TAX=<sum of tax across all lines>
TOTAL=<sum of line_total across all lines>
All values are integer cents.`,
    pythonRef: `import sys
sub = tax_sum = tot = 0
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    q_s, u_s, tier, bps_s = line.split(",")
    q, u, bps = int(q_s), int(u_s), int(bps_s)
    gross = q * u
    if tier == "pro":
        dpct = 10 if q >= 10 else 0
    elif tier == "ent":
        dpct = 20 if q >= 5 else 5
    else:
        dpct = 0
    disc = (gross * dpct) // 100
    net = gross - disc
    tax = (net * bps + 5000) // 10000
    sub += net
    tax_sum += tax
    tot += net + tax
print(f"SUBTOTAL={sub}")
print(f"TAX={tax_sum}")
print(f"TOTAL={tot}")
`,
    visible: [
      {
        stdin: "10,1000,pro,2000\n2,500,std,0\n",
        expected: "SUBTOTAL=10000\nTAX=1800\nTOTAL=11800",
      },
      {
        stdin: "5,250,ent,825\n3,333,ent,825\n",
        expected: "SUBTOTAL=1950\nTAX=161\nTOTAL=2111",
      },
    ],
    reuse: [
      {
        stdin: "9,1000,pro,1000\n1,100,std,5000\n",
        expected: "SUBTOTAL=9100\nTAX=950\nTOTAL=10050",
      },
      {
        stdin: "100,999,ent,2000\n12,1500,pro,750\n4,2000,ent,1500\n",
        expected: "SUBTOTAL=103720\nTAX=18339\nTOTAL=122059",
      },
    ],
  },
  {
    id: "stats_summary",
    domain: "data_science/stats",
    spec: `Read a single line of comma-separated decimal numbers from stdin (whitespace trimmed).
Compute:
- n: integer count of numbers
- mean: arithmetic mean
- median: exact median (average of middle two if n is even)
- stddev: population standard deviation sqrt(sum((x - mean)^2) / n)
- min: minimum value
- max: maximum value
- outliers: integer count of values where stddev > 0 and abs(x - mean) > 2.0 * stddev

Output exactly 7 lines, with floating-point numbers formatted to exactly 2 decimal places:
n=<int>
mean=<2dp>
median=<2dp>
stddev=<2dp>
min=<2dp>
max=<2dp>
outliers=<int>`,
    pythonRef: `import sys, math
vals = sorted(float(x.strip()) for x in sys.stdin.read().strip().split(",") if x.strip())
n = len(vals)
mean = sum(vals) / n
mid = n // 2
median = vals[mid] if n % 2 == 1 else (vals[mid - 1] + vals[mid]) / 2.0
var = sum((x - mean) ** 2 for x in vals) / n
std = math.sqrt(var)
outliers = sum(1 for x in vals if std > 0 and abs(x - mean) > 2.0 * std)
print(f"n={n}")
print(f"mean={mean:.2f}")
print(f"median={median:.2f}")
print(f"stddev={std:.2f}")
print(f"min={vals[0]:.2f}")
print(f"max={vals[-1]:.2f}")
print(f"outliers={outliers}")
`,
    visible: [
      {
        stdin: "10, 12, 11, 13, 12, 10, 11, 12, 11, 100\n",
        expected: "n=10\nmean=20.20\nmedian=11.50\nstddev=26.62\nmin=10.00\nmax=100.00\noutliers=1",
      },
      {
        stdin: "5,5,5,5\n",
        expected: "n=4\nmean=5.00\nmedian=5.00\nstddev=0.00\nmin=5.00\nmax=5.00\noutliers=0",
      },
    ],
    reuse: [
      {
        stdin: "1,2,3,4,5\n",
        expected: "n=5\nmean=3.00\nmedian=3.00\nstddev=1.41\nmin=1.00\nmax=5.00\noutliers=0",
      },
      {
        stdin: "-50, 10, 11, 10, 12, 11, 10, 11, 10, 80\n",
        expected: null,
      },
    ],
  },
  {
    id: "csv_etl",
    domain: "csv/etl",
    spec: `Read CSV rows from stdin. The first line is a header: region,rep,category,units,unit_price,status
All subsequent non-blank lines are data rows (no quoted commas).
Filter out any row whose status is "CANCELLED" or "REFUNDED".
For remaining rows, compute row_revenue = int(units) * int(unit_price) and aggregate total units and total revenue per region.
Sort regions by total revenue descending, breaking ties by region name ascending (ASCII lexicographical).
Output one line per region (no header):
<region>,<total_units>,<total_revenue>`,
    pythonRef: `import sys
lines = [l.strip() for l in sys.stdin if l.strip()]
agg = {}
for line in lines[1:]:
    region, _rep, _cat, u_s, p_s, status = line.split(",")
    if status in ("CANCELLED", "REFUNDED"):
        continue
    u, p = int(u_s), int(p_s)
    prev = agg.get(region, [0, 0])
    prev[0] += u
    prev[1] += u * p
    agg[region] = prev
for region, (u, rev) in sorted(agg.items(), key=lambda kv: (-kv[1][1], kv[0])):
    print(f"{region},{u},{rev}")
`,
    visible: [
      {
        stdin: "region,rep,category,units,unit_price,status\nEMEA,Ann,Pro,3,100,PAID\nNA,Bob,Std,5,50,PAID\nEMEA,Ann,Pro,2,100,CANCELLED\nAPAC,Li,Pro,3,100,PAID\nNA,Bob,Pro,1,50,REFUNDED\n",
        expected: "APAC,3,300\nEMEA,3,300\nNA,5,250",
      },
    ],
    reuse: [
      {
        stdin: "region,rep,category,units,unit_price,status\nWEST,A,X,10,20,PAID\nEAST,B,X,4,100,PAID\nWEST,C,Y,5,40,PAID\nNORTH,D,Z,9,99,REFUNDED\n",
        expected: "EAST,4,400\nWEST,15,400",
      },
    ],
  },
  {
    id: "voxel_car_mini",
    domain: "voxel_car/geometry",
    spec: `Read two integers "W H" from stdin (e.g. "32 12").
Render a deterministic 2D side-profile voxel car grid of width W and height H (x in 0..W-1 left-to-right, y in 0..H-1 top-to-bottom):
Normalize each cell to fractional coordinates fx = (x + 0.5) / W and fy = (y + 0.5) / H:
1. Front wheel center at (0.28, 0.78), rear wheel center at (0.74, 0.78). A cell is a wheel ('O') if ((fx - cx)/0.09)^2 + ((fy - 0.78)/0.16)^2 <= 1.0 for either wheel.
2. Otherwise, a cell is cabin glass ('#') if 0.30 <= fx <= 0.68 and 0.28 <= fy <= 0.52 and (fy >= 0.52 - 0.24 * min(1.0, (fx - 0.30) / 0.14)) and (fy >= 0.52 - 0.24 * min(1.0, (0.68 - fx) / 0.14)).
3. Otherwise, a cell is car body ('=') if 0.10 <= fx <= 0.90 and 0.50 <= fy <= 0.78.
4. Otherwise, background ('.').

Output H lines of W characters each, followed by a final summary line:
COUNTS O=<wheel_count> #=<cabin_count> ==<body_count> .=<bg_count>`,
    pythonRef: `import sys
W, H = map(int, sys.stdin.read().strip().split())
counts = {"O": 0, "#": 0, "=": 0, ".": 0}
for y in range(H):
    row = []
    fy = (y + 0.5) / H
    for x in range(W):
        fx = (x + 0.5) / W
        w1 = ((fx - 0.28) / 0.09) ** 2 + ((fy - 0.78) / 0.16) ** 2 <= 1.0
        w2 = ((fx - 0.74) / 0.09) ** 2 + ((fy - 0.78) / 0.16) ** 2 <= 1.0
        if w1 or w2:
            ch = "O"
        elif (
            0.30 <= fx <= 0.68
            and 0.28 <= fy <= 0.52
            and fy >= 0.52 - 0.24 * min(1.0, (fx - 0.30) / 0.14)
            and fy >= 0.52 - 0.24 * min(1.0, (0.68 - fx) / 0.14)
        ):
            ch = "#"
        elif 0.10 <= fx <= 0.90 and 0.50 <= fy <= 0.78:
            ch = "="
        else:
            ch = "."
        counts[ch] += 1
        row.append(ch)
    print("".join(row))
print(f"COUNTS O={counts['O']} #={counts['#']} =={counts['=']} .={counts['.']}")
`,
    visible: [
      { stdin: "24 8\n", expected: null },
    ],
    reuse: [
      { stdin: "32 10\n", expected: null },
    ],
  },
  {
    id: "html_dashboard",
    domain: "webpage/app",
    spec: `Read service status lines from stdin (one per line, ignoring blank lines).
Each line is pipe-separated: name|status|p95_ms
where status is one of "OK", "WARN", or "DOWN", and p95_ms is an integer.

Overall banner status:
- "OUTAGE" if any service is "DOWN"
- else "DEGRADED" if any service is "WARN"
- else "OPERATIONAL"

Escape HTML special characters in service names in this order: & -> &amp; , < -> &lt; , > -> &gt; , " -> &quot;
Sort services by p95_ms descending, breaking ties by original name ascending (ASCII).

Output exact deterministic HTML (single line per element, no leading indentation):
<section data-status="<OVERALL>">
<h1>Status: <OVERALL></h1>
<ul>
<li class="<status_lowercase>"><escaped_name>: <p95_ms>ms</li>
...
</ul>
</section>`,
    pythonRef: `import sys
rows = []
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    name, status, ms_s = line.split("|")
    rows.append((name, status, int(ms_s)))
statuses = {r[1] for r in rows}
overall = "OUTAGE" if "DOWN" in statuses else ("DEGRADED" if "WARN" in statuses else "OPERATIONAL")
def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace('"', "&quot;")
rows.sort(key=lambda r: (-r[2], r[0]))
print(f'<section data-status="{overall}">')
print(f'<h1>Status: {overall}</h1>')
print('<ul>')
for name, status, ms in rows:
    print(f'<li class="{status.lower()}">{esc(name)}: {ms}ms</li>')
print('</ul>')
print('</section>')
`,
    visible: [
      {
        stdin: 'api|OK|45\nauth & "sso"|WARN|120\nsearch<v2>|OK|120\n',
        expected: '<section data-status="DEGRADED">\n<h1>Status: DEGRADED</h1>\n<ul>\n<li class="warn">auth &amp; &quot;sso&quot;: 120ms</li>\n<li class="ok">search&lt;v2&gt;: 120ms</li>\n<li class="ok">api: 45ms</li>\n</ul>\n</section>',
      },
    ],
    reuse: [
      {
        stdin: "db|DOWN|500\ncache|OK|5\n",
        expected: '<section data-status="OUTAGE">\n<h1>Status: OUTAGE</h1>\n<ul>\n<li class="down">db: 500ms</li>\n<li class="ok">cache: 5ms</li>\n</ul>\n</section>',
      },
      {
        stdin: "web|OK|18\nedge|OK|12\n",
        expected: '<section data-status="OPERATIONAL">\n<h1>Status: OPERATIONAL</h1>\n<ul>\n<li class="ok">web: 18ms</li>\n<li class="ok">edge: 12ms</li>\n</ul>\n</section>',
      },
    ],
  },
  {
    id: "wire_policy_gate",
    domain: "wire_agent_script",
    spec: `Read tool-call requests from stdin (one per line, ignoring blank lines).
Each line is pipe-separated: role|action|resource|bytes|hour_utc
Evaluate rules strictly in this priority order for each request and print one verdict line:
1. If role is not one of "admin", "agent", "viewer" -> print "DENY:unknown_role"
2. If action is not one of "read", "write", "delete" -> print "DENY:unknown_action"
3. If resource starts with "/secrets/" and role != "admin" -> print "DENY:secret_access"
4. If role == "viewer" and action != "read" -> print "DENY:read_only"
5. If action == "delete" and role != "admin" -> print "DENY:delete_forbidden"
6. If int(bytes) > 1048576 and role != "admin" -> print "DENY:quota_exceeded"
7. If action != "read" and 2 <= int(hour_utc) <= 4 and role != "admin" -> print "DENY:maintenance_window"
8. Otherwise -> print "ALLOW"`,
    pythonRef: `import sys
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    role, action, res, bytes_s, hour_s = line.split("|")
    b, h = int(bytes_s), int(hour_s)
    if role not in ("admin", "agent", "viewer"):
        print("DENY:unknown_role")
    elif action not in ("read", "write", "delete"):
        print("DENY:unknown_action")
    elif res.startswith("/secrets/") and role != "admin":
        print("DENY:secret_access")
    elif role == "viewer" and action != "read":
        print("DENY:read_only")
    elif action == "delete" and role != "admin":
        print("DENY:delete_forbidden")
    elif b > 1048576 and role != "admin":
        print("DENY:quota_exceeded")
    elif action != "read" and 2 <= h <= 4 and role != "admin":
        print("DENY:maintenance_window")
    else:
        print("ALLOW")
`,
    visible: [
      {
        stdin: "agent|read|/docs/a|1024|3\nagent|write|/docs/a|1024|3\nviewer|write|/docs/a|10|12\nagent|read|/secrets/key|10|12\nadmin|delete|/secrets/key|9999999|3\n",
        expected: "ALLOW\nDENY:maintenance_window\nDENY:read_only\nDENY:secret_access\nALLOW",
      },
    ],
    reuse: [
      {
        stdin: "guest|read|/a|1|10\nagent|exec|/a|1|10\nagent|delete|/a|1|10\nagent|write|/a|2000000|10\nagent|write|/a|1048576|5\n",
        expected: "DENY:unknown_role\nDENY:unknown_action\nDENY:delete_forbidden\nDENY:quota_exceeded\nALLOW",
      },
    ],
  },
];

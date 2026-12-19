use super::types::Blackboard;

fn escape_json_for_html_script(raw_json: &str) -> String {
    let mut out = String::with_capacity(raw_json.len());
    for ch in raw_json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

pub fn export_dag_html(board: &Blackboard) -> String {
    let payload = serde_json::json!({
        "nodes": board.nodes,
        "edges": board.edges,
        "attempts": board.attempts.len(),
        "deliverables": board.deliverables.len(),
        "entries": board.entries.len(),
        "intents": board.intents.len(),
    });
    let safe_json = escape_json_for_html_script(
        &serde_json::to_string(&payload).unwrap_or_else(|_| "{\"nodes\":[],\"edges\":[]}".to_owned()),
    );

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>qioqio-harness — Evidence &amp; Causal DAG</title>
<style>
  /* BEGIN QIOQIO SHARED TOKENS */
  :root {{
    color-scheme: light dark;
    --qio-canvas: #FAF7F2;
    --qio-sidebar: #F1ECE5;
    --qio-surface: #FFFCF8;
    --qio-raised: #FFFFFF;
    --qio-sunken: #EAE5DD;
    --qio-hover: #EAE5DD;
    --qio-selection: #E3EDF5;
    --qio-code-inline: #F0EBE4;
    --qio-text: #22252C;
    --qio-secondary: #545B65;
    --qio-muted: #636A73;
    --qio-line: #DCD3C9;
    --qio-line-subtle: #E9E2D9;
    --qio-focus: #326DA0;
    --qio-accent: #326DA0;
    --qio-on-accent: #FFFFFF;
    --qio-accent-soft: #E3EDF5;
    --qio-success: #26734F;
    --qio-success-soft: #26734F1A;
    --qio-warning: #8B5B12;
    --qio-warning-soft: #8B5B121A;
    --qio-danger: #B33E45;
    --qio-danger-soft: #B33E451A;
    --qio-diff-add-bg: #26734F18;
    --qio-diff-add-fg: #26734F;
    --qio-diff-del-bg: #B33E4518;
    --qio-diff-del-fg: #B33E45;
  }}
  @media (prefers-color-scheme: dark) {{
    :root {{
      --qio-canvas: #15181D;
      --qio-sidebar: #191C21;
      --qio-surface: #20242B;
      --qio-raised: #292E36;
      --qio-sunken: #252A31;
      --qio-hover: #252A31;
      --qio-selection: #263748;
      --qio-code-inline: #272D37;
      --qio-text: #F3ECE3;
      --qio-secondary: #B7BAC1;
      --qio-muted: #9499A4;
      --qio-line: #3D424B;
      --qio-line-subtle: #2B3037;
      --qio-focus: #78B4E5;
      --qio-accent: #78B4E5;
      --qio-on-accent: #141A20;
      --qio-accent-soft: #263748;
      --qio-success: #77C7A0;
      --qio-success-soft: #77C7A022;
      --qio-warning: #E6BA6D;
      --qio-warning-soft: #E6BA6D22;
      --qio-danger: #F08B91;
      --qio-danger-soft: #F08B9122;
      --qio-diff-add-bg: #16A34A24;
      --qio-diff-add-fg: #77C7A0;
      --qio-diff-del-bg: #DC262624;
      --qio-diff-del-fg: #F08B91;
    }}
  }}
  /* END QIOQIO SHARED TOKENS */
  :root {{
    --bg: var(--qio-canvas);
    --panel: var(--qio-surface);
    --border: var(--qio-line);
    --text: var(--qio-text);
    --muted: var(--qio-muted);
    --hard: #ef4444;
    --scoped: #f59e0b;
    --enverr: #64748b;
    --reopen: #06b6d4;
    --fact: #3b82f6;
    --deliv: #10b981;
    --intent: #a855f7;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    display: flex;
    flex-direction: column;
    height: 100vh;
  }}
  header {{
    padding: 12px 18px;
    background: var(--panel);
    border-bottom: 1px solid var(--border);
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
    align-items: center;
    justify-content: space-between;
  }}
  .title {{ font-size: 14px; font-weight: 700; letter-spacing: 0.04em; }}
  .stats {{ font-size: 12px; color: var(--muted); }}
  .filters {{ display: flex; flex-wrap: wrap; gap: 6px; }}
  button.flt {{
    background: var(--qio-raised);
    color: var(--text);
    border: 1px solid var(--border);
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 12px;
    cursor: pointer;
  }}
  button.flt.active {{ border-color: var(--qio-focus); background: var(--qio-selection); }}
  button.flt:focus-visible {{ outline: 2px solid var(--qio-focus); outline-offset: 2px; }}
  main {{
    flex: 1;
    display: grid;
    grid-template-columns: 1fr 340px;
    min-height: 0;
  }}
  .canvas-wrap {{
    position: relative;
    overflow: auto;
    background: var(--bg);
  }}
  svg#dag {{ display: block; min-width: 100%; min-height: 100%; }}
  aside {{
    background: var(--panel);
    border-left: 1px solid var(--border);
    padding: 14px;
    overflow-y: auto;
    font-size: 12px;
    line-height: 1.5;
  }}
  .kv {{ margin-bottom: 8px; }}
  .k {{ color: var(--muted); font-size: 11px; text-transform: uppercase; }}
  .v {{ word-break: break-word; white-space: pre-wrap; }}
  .badge {{
    display: inline-block;
    padding: 2px 7px;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 700;
  }}
  .legend {{ display: flex; gap: 10px; flex-wrap: wrap; font-size: 11px; color: var(--muted); }}
  .dot {{ display: inline-block; width: 9px; height: 9px; border-radius: 50%; margin-right: 4px; }}
</style>
</head>
<body>
<header>
  <div>
    <div class="title">QIOQIO EVIDENCE LEDGER &amp; CAUSAL DAG</div>
    <div class="stats" id="stats"></div>
  </div>
  <div class="filters" id="filters">
    <button class="flt active" data-filter="all">All</button>
    <button class="flt" data-filter="fact">Facts</button>
    <button class="flt" data-filter="attempt">Attempts</button>
    <button class="flt" data-filter="deliverable">Deliverables</button>
    <button class="flt" data-filter="reopen_candidate">ReopenCandidates</button>
    <button class="flt" data-filter="hard_closed">HardClosed</button>
  </div>
  <div class="legend">
    <span><i class="dot" style="background:var(--fact)"></i>Fact</span>
    <span><i class="dot" style="background:var(--hard)"></i>HardClosed</span>
    <span><i class="dot" style="background:var(--scoped)"></i>ScopedTried</span>
    <span><i class="dot" style="background:var(--enverr)"></i>EnvError</span>
    <span><i class="dot" style="background:var(--reopen)"></i>ReopenCandidate</span>
    <span><i class="dot" style="background:var(--deliv)"></i>Deliverable</span>
  </div>
</header>
<main>
  <div class="canvas-wrap"><svg id="dag"></svg></div>
  <aside id="inspector">
    <div class="k">Inspector</div>
    <div class="v" style="color:var(--muted)">Click any node to inspect target, vector, input scope, evidence event ID, command snapshot, exit code, and causal parents.</div>
  </aside>
</main>
<script>
const GRAPH = {safe_json};
const COLORS = {{
  hard_closed: "#ef4444",
  scoped_tried: "#f59e0b",
  env_error: "#64748b",
  reopen_candidate: "#06b6d4",
  fact: "#3b82f6",
  deliverable: "#10b981",
  intent: "#a855f7",
  finding: "#60a5fa",
  hint: "#8b5cf6"
}};
function nodeColor(n) {{
  if (n.status === "reopen_candidate") return COLORS.reopen_candidate;
  if (n.grade && COLORS[n.grade]) return COLORS[n.grade];
  if (n.node_type === "deliverable" && n.status === "rejected") return COLORS.hard_closed;
  return COLORS[n.node_type] || "#475569";
}}
function esc(s) {{
  return String(s == null ? "" : s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}}
function matchesFilter(n, flt) {{
  if (flt === "all") return true;
  if (flt === "reopen_candidate") return n.status === "reopen_candidate";
  if (flt === "hard_closed") return n.grade === "hard_closed";
  return n.node_type === flt;
}}
function computeDepths(nodes) {{
  const map = new Map(nodes.map(n => [n.id, n]));
  const memo = new Map();
  function depth(id, visiting) {{
    if (memo.has(id)) return memo.get(id);
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const n = map.get(id);
    let d = 0;
    if (n && Array.isArray(n.from_facts)) {{
      for (const p of n.from_facts) {{
        if (map.has(p)) d = Math.max(d, depth(p, visiting) + 1);
      }}
    }}
    visiting.delete(id);
    memo.set(id, d);
    return d;
  }}
  for (const n of nodes) depth(n.id, new Set());
  return memo;
}}
function showInspector(n) {{
  const box = document.getElementById("inspector");
  const fields = [
    ["ID", n.id],
    ["Type", n.node_type],
    ["Layer", n.layer],
    ["Grade", n.grade || "-"],
    ["Status", n.status || "-"],
    ["Target", n.target || "-"],
    ["Vector", n.vector || "-"],
    ["Input Scope", n.input_scope ? (n.input_scope.count + " items | " + n.input_scope.hash + " | " + n.input_scope.summary) : "-"],
    ["Evidence Event ID", n.evidence_event_id || "-"],
    ["Exit Code", n.exit_code != null ? n.exit_code : "-"],
    ["Command Snapshot", n.command_snapshot || "-"],
    ["From Facts", (n.from_facts && n.from_facts.length) ? n.from_facts.join(", ") : "-"],
    ["Summary", n.summary || "-"]
  ];
  box.innerHTML = "<div class='kv'><span class='badge' style='background:" + nodeColor(n) + ";color:#0b0f17'>" + esc(n.label) + "</span></div>" +
    fields.map(([k, v]) => "<div class='kv'><div class='k'>" + esc(k) + "</div><div class='v'>" + esc(v) + "</div></div>").join("");
}}
function render(flt) {{
  const svg = document.getElementById("dag");
  const visible = GRAPH.nodes.filter(n => matchesFilter(n, flt));
  const visibleIds = new Set(visible.map(n => n.id));
  const depths = computeDepths(visible);
  const cols = new Map();
  for (const n of visible) {{
    const d = depths.get(n.id) || 0;
    if (!cols.has(d)) cols.set(d, []);
    cols.get(d).push(n);
  }}
  const colKeys = Array.from(cols.keys()).sort((a, b) => a - b);
  const pos = new Map();
  const nodeW = 220, nodeH = 66, colGap = 280, rowGap = 92;
  let maxH = 420;
  colKeys.forEach((d, cIdx) => {{
    const list = cols.get(d);
    list.forEach((n, rIdx) => {{
      const x = 36 + cIdx * colGap;
      const y = 36 + rIdx * rowGap;
      pos.set(n.id, {{ x, y }});
      maxH = Math.max(maxH, y + nodeH + 40);
    }});
  }});
  const maxW = Math.max(760, 36 + Math.max(1, colKeys.length) * colGap + 40);
  svg.setAttribute("width", String(maxW));
  svg.setAttribute("height", String(maxH));
  let html = "<defs><marker id='arr' markerWidth='8' markerHeight='8' refX='7' refY='3.5' orient='auto'><polygon points='0 0, 8 3.5, 0 7' fill='#64748b'/></marker></defs>";
  for (const e of GRAPH.edges) {{
    if (!visibleIds.has(e.from) || !visibleIds.has(e.to)) continue;
    const p1 = pos.get(e.from), p2 = pos.get(e.to);
    if (!p1 || !p2) continue;
    const x1 = p1.x + nodeW, y1 = p1.y + nodeH / 2;
    const x2 = p2.x, y2 = p2.y + nodeH / 2;
    const mx = (x1 + x2) / 2;
    const stroke = e.relation === "reopens" ? "#06b6d4" : "#475569";
    html += `<path d="M ${{x1}} ${{y1}} C ${{mx}} ${{y1}}, ${{mx}} ${{y2}}, ${{x2}} ${{y2}}" fill="none" stroke="${{stroke}}" stroke-width="1.8" marker-end="url(#arr)"/>`;
  }}
  for (const n of visible) {{
    const p = pos.get(n.id);
    const col = nodeColor(n);
    const sub = n.grade || n.status || n.node_type;
    html += `<g class="dag-node" data-id="${{esc(n.id)}}" transform="translate(${{p.x}},${{p.y}})" style="cursor:pointer">
      <rect width="${{nodeW}}" height="${{nodeH}}" rx="8" fill="var(--panel)" stroke="${{col}}" stroke-width="2"/>
      <text x="10" y="23" fill="var(--text)" font-size="12" font-weight="700">${{esc(n.label.slice(0, 26))}}</text>
      <text x="10" y="42" fill="${{col}}" font-size="11">${{esc(sub)}}</text>
      <text x="10" y="57" fill="var(--muted)" font-size="10">${{esc((n.summary || "").slice(0, 30))}}</text>
    </g>`;
  }}
  svg.innerHTML = html;
  svg.querySelectorAll(".dag-node").forEach(el => {{
    el.addEventListener("click", () => {{
      const id = el.getAttribute("data-id");
      const found = GRAPH.nodes.find(x => x.id === id);
      if (found) showInspector(found);
    }});
  }});
}}
document.getElementById("stats").textContent =
  `nodes=${{GRAPH.nodes.length}} · edges=${{GRAPH.edges.length}} · attempts=${{GRAPH.attempts}} · deliverables=${{GRAPH.deliverables}} · intents=${{GRAPH.intents}}`;
document.getElementById("filters").addEventListener("click", e => {{
  const btn = e.target.closest("button.flt");
  if (!btn) return;
  document.querySelectorAll("button.flt").forEach(b => b.classList.remove("active"));
  btn.classList.add("active");
  render(btn.getAttribute("data-filter"));
}});
render("all");
</script>
</body>
</html>"##
    )
}

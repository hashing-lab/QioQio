#!/usr/bin/env python3
"""QioQio UI Quality Lab — report generator.

Reads:
  qa-output/qa-results.jsonl            one record per QA case
  qa-output/screenshots/screenshot-manifest.jsonl
  qa/manifests/defects.json             curated defect entries
Writes (into qa-output/):
  TEST_RESULTS.json, UI_DEFECTS.json, UI_DEFECTS.md, UI_COVERAGE_MATRIX.csv,
  SCREENSHOT_MANIFEST.json, PERFORMANCE_REPORT.md, report.html
"""
import json
import collections
import csv
import html
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "qa-output"
QA = OUT / "qa-results.jsonl"
SHOTS = OUT / "screenshots" / "screenshot-manifest.jsonl"
DEFECTS = ROOT / "qa" / "manifests" / "defects.json"

raw = [json.loads(l) for l in QA.read_text().splitlines() if l.strip()] if QA.exists() else []
# Keep the LAST record per case name (later runs supersede earlier ones).
seen = {}
for r in raw:
    seen[r["case"]] = r
rows = list(seen.values())
shots = [json.loads(l) for l in SHOTS.read_text().splitlines() if l.strip()] if SHOTS.exists() else []
defects_doc = json.loads(DEFECTS.read_text()) if DEFECTS.exists() else {"defects": []}

counts = collections.Counter(r["status"] for r in rows)
perf = [r for r in rows if r["status"] == "PERF"]
notes = [r for r in rows if r["status"] == "NOTE"]
fails = [r for r in rows if r["status"] == "FAIL"]

# ---------------------------------------------------------------- TEST_RESULTS.json
result_doc = {
    "commit": next((r.get("commit") for r in rows if r.get("commit")), "") or "192dd915401edee82d3df0eeb453f1b8290fb6d8",
    "totals": dict(counts),
    "cases": rows,
}
(OUT / "TEST_RESULTS.json").write_text(json.dumps(result_doc, indent=2, ensure_ascii=False))

# ---------------------------------------------------------------- UI_DEFECTS
(OUT / "UI_DEFECTS.json").write_text(json.dumps(defects_doc, indent=2, ensure_ascii=False))
md = ["# QioQio UI 缺陷报告（UI_DEFECTS）", "",
      f"- 测试 Commit: `{defects_doc.get('commit','')}`",
      f"- 平台: {defects_doc.get('platform','')}", "",
      "| ID | 严重度 | 状态 | 标题 |", "|---|---|---|---|"]
for d in defects_doc.get("defects", []):
    md.append(f"| {d['id']} | {d['severity']} | {d['status']} | {d['title']} |")
md.append("")
for d in defects_doc.get("defects", []):
    md += [f"## {d['id']} — {d['title']}", "",
           f"- **严重度**: {d['severity']}　**状态**: {d['status']}　**区域**: {d.get('area','')}",
           f"- **语言/主题/窗口**: {d.get('language','')} / {d.get('theme','')} / {d.get('window','')}",
           "- **前置条件**: " + "; ".join(d.get("preconditions", [])),
           "- **复现步骤**:"]
    md += [f"  {i+1}. {s}" for i, s in enumerate(d.get("reproduction_steps", []))]
    if "impact_matrix" in d:
        md += ["- **影响矩阵**:"]
        md += [f"  - `{k}`: {v}" for k, v in d["impact_matrix"].items()]
    md += [f"- **预期**: {d['expected']}", f"- **实际**: {d['actual']}",
           f"- **复现率**: {d.get('reproduction_rate','')}",
           f"- **证据测试**: `{d.get('evidence_test','')}`",
           f"- **证据记录**: `{d.get('evidence_record','')}`",
           "- **相关源码**: " + "; ".join(f"`{s}`" for s in d.get("related_source", [])),
           f"- **疑似根因**: {d.get('suspected_cause','')}",
           f"- **修复建议**: {d.get('suggested_fix','')}", ""]
(OUT / "UI_DEFECTS.md").write_text("\n".join(md))

# ---------------------------------------------------------------- Coverage matrix
scenes = sorted({s["scene"] for s in shots})
themes = sorted({s["theme"] for s in shots})
langs = sorted({s["language"] for s in shots})
sizes = sorted({s["window"] for s in shots}, key=lambda w: int(w.split("x")[0]))
fonts = sorted({str(s.get("font_ui_px")) for s in shots})
with (OUT / "UI_COVERAGE_MATRIX.csv").open("w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["scene"] + [f"theme:{t}" for t in themes] + [f"lang:{l}" for l in langs]
               + [f"size:{s}" for s in sizes] + [f"font:{p}" for p in fonts])
    for sc in scenes:
        row = [sc]
        ss = [s for s in shots if s["scene"] == sc]
        row += ["Y" if any(s["theme"] == t for s in ss) else "-" for t in themes]
        row += ["Y" if any(s["language"] == l for s in ss) else "-" for l in langs]
        row += ["Y" if any(s["window"] == sz for s in ss) else "-" for sz in sizes]
        row += ["Y" if any(str(s.get("font_ui_px")) == p for s in ss) else "-" for p in fonts]
        w.writerow(row)

(OUT / "SCREENSHOT_MANIFEST.json").write_text(json.dumps(shots, indent=2, ensure_ascii=False))

# ---------------------------------------------------------------- Performance report
pf = ["# 性能基线报告（PERFORMANCE_REPORT）", "",
      "环境: Linux Manjaro 6.12, 共享 CARGO_TARGET_DIR, 无头 WGPU 离屏渲染, Debug 构建。",
      "护栏为本机校准值；样本数据才是交付物。所有数字仅适用于本测试环境。", "",
      "| 用例 | avg_ms | 明细 |", "|---|---|---|"]
for r in perf:
    pf.append(f"| `{r['case']}` | {r.get('duration_ms','')} | {r.get('detail','')[:120]} |")
pf.append("")
(OUT / "PERFORMANCE_REPORT.md").write_text("\n".join(pf))


# ---------------------------------------------------------------- Testability gaps + case list
gaps = defects_doc.get("testability_gaps", [])
tg = ["# 可测试性缺口（TESTABILITY_GAPS）", "",
      "以下缺口只记录与最小接口建议，不修改任何生产代码。", ""]
for g in gaps:
    tg += [f"## {g['area']}", "", g["detail"], "", f"- 相关源码: `{g['source']}`", ""]
(OUT / "TESTABILITY_GAPS.md").write_text("\n".join(tg))

suite_map = {
    "qa_audit_navigation": "navigation",
    "qa_audit_layout": "layout",
    "qa_audit_composer": "composer",
    "qa_audit_sessions": "sessions",
    "qa_audit_timeline": "timeline",
    "qa_audit_boundary": "boundary",
    "qa_audit_perf": "performance",
    "qa_audit_i18n": "i18n",
    "qa_audit_keyboard": "keyboard",
    "qa_audit_overlays": "overlays",
    "qa_audit_terminal": "terminal",
    "qa_audit_provider_modal": "provider_modal",
}
cases_doc = {
    "commit": result_doc["commit"],
    "test_files": sorted(suite_map),
    "cases": [
        {"case": r["case"], "suite": suite_map.get(r["case"].split("_")[1] if False else "", ""),
         "status": r["status"], "detail": r.get("detail", "")}
        for r in rows
    ],
}
# attach suite by prefix
for c in cases_doc["cases"]:
    for f, name in suite_map.items():
        if c["case"].startswith("qa_" + name.split("_")[0][:6]) or c["case"].startswith(
            {"navigation": "qa_nav", "layout": "qa_layout", "composer": "qa_composer",
             "sessions": "qa_sessions", "timeline": "qa_timeline", "boundary": "qa_boundary",
             "performance": "qa_perf", "i18n": "qa_i18n", "keyboard": "qa_kb",
             "overlays": "qa_overlay", "terminal": "qa_term",
             "provider_modal": "qa_prov"}[name]
        ):
            c["suite"] = name
            break
(OUT / "UI_TEST_CASES.json").write_text(json.dumps(cases_doc, indent=2, ensure_ascii=False))

# ---------------------------------------------------------------- HTML dashboard
def esc(s):
    return html.escape(str(s))

theme_of_shot = {}
for s in shots:
    theme_of_shot.setdefault(s["scene"], set()).add(s["theme"])

part = ["<!doctype html><html><head><meta charset='utf-8'><title>QioQio QA Dashboard</title>",
        "<style>",
        "body{font-family:system-ui,sans-serif;margin:0;background:#FAF7F2;color:#22252C}",
        "header{padding:18px 28px;background:#FFFFFF;border-bottom:1px solid #E5E0D8}",
        "h1{font-size:20px;margin:0} .sub{color:#6B7280;font-size:13px;margin-top:4px}",
        ".kpis{display:flex;gap:14px;padding:16px 28px;flex-wrap:wrap}",
        ".kpi{background:#FFFCF8;border:1px solid #E5E0D8;border-radius:10px;padding:12px 18px;min-width:110px}",
        ".kpi b{font-size:26px;display:block} .kpi span{font-size:12px;color:#6B7280}",
        ".fail b{color:#B3261E}.pass b{color:#1B7F4B}",
        "section{padding:8px 28px 20px}",
        "table{border-collapse:collapse;width:100%;background:#FFFCF8;font-size:13px}",
        "th,td{border:1px solid #E5E0D8;padding:6px 10px;text-align:left}",
        "th{background:#F1ECE5}",
        ".tag{display:inline-block;padding:1px 8px;border-radius:999px;font-size:12px}",
        ".P{background:#E3EDF5;color:#326DA0}.F{background:#F6DEDC;color:#B3261E}",
        ".N{background:#EFEDE8;color:#6B7280}.Pr{background:#E7F0EA;color:#1B7F4B}",
        "input,select{padding:6px 8px;border:1px solid #E5E0D8;border-radius:8px;margin-right:8px}",
        ".gallery{display:grid;grid-template-columns:repeat(auto-fill,minmax(230px,1fr));gap:12px}",
        ".card{background:#FFFCF8;border:1px solid #E5E0D8;border-radius:10px;overflow:hidden}",
        ".card img{width:100%;display:block;cursor:zoom-in}",
        ".card .cap{font-size:11px;padding:6px 8px;color:#6B7280;word-break:break-all}",
        "</style></head><body>",
        "<header><h1>QioQio UI Quality Lab — QA Dashboard</h1>",
        f"<div class='sub'>commit 192dd91 · linux headless WGPU · generated from qa-results.jsonl "
        f"({len(rows)} records) + screenshot-manifest ({len(shots)} shots)</div></header>",
        "<div class='kpis'>",
        f"<div class='kpi pass'><b>{counts.get('PASS',0)}</b><span>Passed</span></div>",
        f"<div class='kpi fail'><b>{counts.get('FAIL',0)}</b><span>Failed (defect evidence)</span></div>",
        f"<div class='kpi'><b>{counts.get('NOTE',0)}</b><span>Notes / Testability</span></div>",
        f"<div class='kpi'><b>{counts.get('PERF',0)}</b><span>Perf baselines</span></div>",
        f"<div class='kpi'><b>{len(defects_doc.get('defects',[]))}</b><span>Confirmed defects</span></div>",
        f"<div class='kpi'><b>{len(shots)}</b><span>Screenshots</span></div>",
        "</div>",
        "<section><h3>缺陷列表</h3><table><tr><th>ID</th><th>严重度</th><th>标题</th><th>区域</th><th>影响窗口</th></tr>"]
for d in defects_doc.get("defects", []):
    part.append(f"<tr><td><b>{esc(d['id'])}</b></td><td><span class='tag F'>{esc(d['severity'])}</span></td>"
                f"<td>{esc(d['title'])}<br><small style='color:#6B7280'>{esc(d.get('actual',''))[:160]}</small></td>"
                f"<td>{esc(d.get('area',''))}</td><td>{esc(d.get('window',''))}</td></tr>")
part.append("</table></section>")

part.append("<section><h3>用例结果（筛选）</h3>"
            "<div>状态 <select id='fs' onchange='flt()'>"
            "<option>all</option><option>PASS</option><option>FAIL</option><option>NOTE</option><option>PERF</option></select>"
            "关键字 <input id='fq' oninput='flt()' placeholder='case 名…'></div>"
            "<table id='ct'><tr><th>case</th><th>status</th><th>detail</th><th>ms</th></tr>")
for r in rows:
    cls = {"PASS": "P", "FAIL": "F", "NOTE": "N", "PERF": "Pr"}.get(r["status"], "N")
    part.append(f"<tr data-s='{r['status']}'><td>{esc(r['case'])}</td>"
                f"<td><span class='tag {cls}'>{r['status']}</span></td>"
                f"<td>{esc(r.get('detail',''))[:200]}</td><td>{r.get('duration_ms','')}</td></tr>")
part.append("</table></section>")

part.append("<section><h3>截图画廊（按主题分目录，相对路径可离线打开）</h3><div class='gallery' id='g'></div></section>")
part.append("""<script>
function flt(){const s=fs.value,q=fq.value.toLowerCase();
[...ct.rows].slice(1).forEach(tr=>{const ok=(s==='all'||tr.dataset.s===s)&&tr.textContent.toLowerCase().includes(q);tr.style.display=ok?'':'none';});}
const shots=""" + json.dumps([{k: s.get(k) for k in ("scene","theme","language","window","font_ui_px","path")} for s in shots]) + """;
const g=document.getElementById('g');
shots.forEach(s=>{const d=document.createElement('div');d.className='card';
d.innerHTML=`<img loading="lazy" src="${s.path}" onclick="this.requestFullscreen?this.requestFullscreen():window.open(this.src)" loading="lazy">
<div class="cap">${s.scene} · ${s.theme} · ${s.language} · ${s.window} · ${s.font_ui_px}px</div>`;g.appendChild(d);});
</script></body></html>""")
(OUT / "report.html").write_text("\n".join(part))

print(f"reports written to {OUT}")
print(f"cases: {dict(counts)}; shots: {len(shots)}; defects: {len(defects_doc.get('defects', []))}")

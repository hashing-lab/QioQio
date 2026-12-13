(() => {
  const TOKEN_KEY = "qioqio_remote_device_token";
  const ROLE_KEY = "qioqio_remote_device_role";
  let token = localStorage.getItem(TOKEN_KEY) || "";
  let role = localStorage.getItem(ROLE_KEY) || "";
  let ws = null;
  let activeSessionId = null;
  let lastSeq = 0;

  const $ = (id) => document.getElementById(id);
  const pill = $("conn-pill");
  const pairView = $("pair-view");
  const sessionsView = $("sessions-view");
  const chatView = $("chat-view");

  function setPairedUI(paired) {
    pairView.classList.toggle("hidden", paired);
    sessionsView.classList.toggle("hidden", !paired || !!activeSessionId);
    chatView.classList.toggle("hidden", !paired || !activeSessionId);
    $("btn-refresh").classList.toggle("hidden", !paired);
    $("btn-logout").classList.toggle("hidden", !paired);
    pill.textContent = paired ? (activeSessionId ? "已附着" : "已配对") : "未配对";
    $("role-pill").textContent = role ? `角色: ${role}` : "";
  }

  async function loadSessions() {
    if (!token) return;
    const res = await fetch("/api/remote/sessions", { headers: { Authorization: `Bearer ${token}` } });
    if (res.status === 401) { logout(); return; }
    const data = await res.json();
    const list = $("sessions-list");
    list.innerHTML = "";
    if (!data.sessions || data.sessions.length === 0) {
      list.innerHTML = '<div class="muted">暂无活跃会话（可在 Desktop 或 CLI 中启动会话）。</div>';
      return;
    }
    for (const s of data.sessions) {
      const el = document.createElement("button");
      el.type = "button";
      el.className = "session-item";
      const details = document.createElement("span");
      const title = document.createElement("strong");
      title.textContent = s.session_id;
      const meta = document.createElement("span");
      meta.className = "muted session-meta";
      meta.textContent = `${s.source} · seq ${s.head_seq} · ${s.status}`;
      const badge = document.createElement("span");
      badge.className = "pill";
      badge.textContent = s.pending_hitl_count > 0 ? `待审批 ${s.pending_hitl_count}` : "进入";
      details.append(title, meta);
      el.append(details, badge);
      el.onclick = () => attachSession(s.session_id);
      list.appendChild(el);
    }
  }

  function appendMsg(cls, text) {
    const div = document.createElement("div");
    div.className = `msg ${cls}`;
    div.textContent = text;
    const tl = $("timeline");
    tl.appendChild(div);
    tl.scrollTop = tl.scrollHeight;
  }

  async function attachSession(sid) {
    if (ws) { ws.close(); ws = null; }
    activeSessionId = sid;
    lastSeq = 0;
    $("active-session-title").textContent = sid;
    $("timeline").innerHTML = "";
    $("hitl-slot").innerHTML = "";
    setPairedUI(true);
    await connectWs();
  }

  async function connectWs() {
    if (!token || !activeSessionId) return;
    const tRes = await fetch("/api/remote/ws-ticket", { method: "POST", headers: { Authorization: `Bearer ${token}` } });
    if (!tRes.ok) { appendMsg("hitl", "获取短期 WS 票据失败，请重新配对。"); return; }
    const { ticket } = await tRes.json();
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    ws = new WebSocket(`${proto}//${location.host}/api/remote/sessions/${encodeURIComponent(activeSessionId)}/ws?ticket=${encodeURIComponent(ticket)}`);
    ws.onopen = () => {
      ws.send(JSON.stringify({ type: "hello", protocol_version: 1, client_os: "browser", subscribe_from_seq: lastSeq }));
      pill.textContent = "实时已连接";
    };
    ws.onmessage = (ev) => {
      const frame = JSON.parse(ev.data);
      if (frame.type === "event_delta") {
        lastSeq = Math.max(lastSeq, frame.seq || 0);
        const p = frame.event && frame.event.payload;
        if (p && p.UserInput) appendMsg("user", `You: ${p.UserInput.content}`);
        else if (p && p.ModelResponse) appendMsg("", p.ModelResponse.content);
        else if (p && p.ToolResult) appendMsg("", `[Tool ${p.ToolResult.tool_name}] ${p.ToolResult.output.content}`);
      } else if (frame.type === "pending_hitl") {
        const slot = $("hitl-slot");
        const card = document.createElement("div");
        card.className = "msg hitl";
        card.innerHTML = `<strong>待审批 (${frame.request_id})</strong><div>${frame.prompt}</div><div class="muted">${frame.high_risk_reason}</div>`;
        const row = document.createElement("div");
        row.className = "row";
        const okBtn = document.createElement("button");
        okBtn.textContent = "批准";
        okBtn.onclick = () => { ws.send(JSON.stringify({ type: "hitl_decision", request_id: frame.request_id, approved: true })); card.remove(); };
        const noBtn = document.createElement("button");
        noBtn.className = "danger";
        noBtn.textContent = "拒绝";
        noBtn.onclick = () => { ws.send(JSON.stringify({ type: "hitl_decision", request_id: frame.request_id, approved: false })); card.remove(); };
        row.append(okBtn, noBtn);
        card.appendChild(row);
        slot.appendChild(card);
      } else if (frame.type === "error") {
        appendMsg("hitl", `[${frame.code}] ${frame.message}`);
      }
    };
    ws.onclose = () => {
      pill.textContent = "已断开";
      if (activeSessionId && token) setTimeout(() => { if (activeSessionId && token) connectWs(); }, 2500);
    };
  }

  function logout() {
    if (ws) { ws.close(); ws = null; }
    token = ""; role = ""; activeSessionId = null;
    localStorage.removeItem(TOKEN_KEY); localStorage.removeItem(ROLE_KEY);
    setPairedUI(false);
  }

  $("btn-pair").onclick = async () => {
    const pair_id = $("in-pair-id").value.trim();
    const device_name = $("in-device-name").value.trim() || navigator.userAgent.slice(0, 32);
    if (!pair_id) return;
    $("pair-status").textContent = "正在申请配对...";
    const res = await fetch("/api/remote/pair/claim", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ pair_id, device_name, requested_role: "operator" }),
    });
    const data = await res.json();
    if (!res.ok) { $("pair-status").textContent = `失败: ${data.error || res.status}`; return; }
    $("pair-status").textContent = `请在主机确认 6 位核对码：${data.confirm_code}`;
    const timer = setInterval(async () => {
      const pRes = await fetch(`/api/remote/pair/poll?pair_id=${encodeURIComponent(pair_id)}&poll_secret=${encodeURIComponent(data.poll_secret)}`);
      const pData = await pRes.json();
      if (pData.status === "approved") {
        clearInterval(timer);
        token = pData.device_token; role = pData.role;
        localStorage.setItem(TOKEN_KEY, token); localStorage.setItem(ROLE_KEY, role);
        setPairedUI(true); loadSessions();
      } else if (pData.status === "rejected" || pData.status === "expired") {
        clearInterval(timer);
        $("pair-status").textContent = `配对已${pData.status === "rejected" ? "拒绝" : "过期"}`;
      }
    }, 1500);
  };

  $("btn-send").onclick = () => {
    const text = $("in-prompt").value.trim();
    if (!text || !ws || ws.readyState !== 1) return;
    ws.send(JSON.stringify({ type: "follow_up", prompt: text, attachments: [] }));
    $("in-prompt").value = "";
  };
  $("btn-compact").onclick = () => { if (ws && ws.readyState === 1) ws.send(JSON.stringify({ type: "compact" })); };
  $("btn-cancel").onclick = () => { if (ws && ws.readyState === 1) ws.send(JSON.stringify({ type: "cancel_current_turn" })); };
  $("btn-back").onclick = () => { if (ws) { ws.close(); ws = null; } activeSessionId = null; setPairedUI(true); loadSessions(); };
  $("btn-refresh").onclick = loadSessions;
  $("btn-logout").onclick = logout;

  const urlPair = new URLSearchParams(location.search).get("pair");
  if (urlPair) $("in-pair-id").value = urlPair;
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
  setPairedUI(!!token);
  if (token) loadSessions();
})();

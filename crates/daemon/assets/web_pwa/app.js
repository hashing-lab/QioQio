(() => {
  "use strict";

  const STORAGE_KEY = "qioqio_companion_session_v2";
  const $ = (id) => document.getElementById(id);

  // Strict safe DOM helper (zero innerHTML on untrusted content).
  function el(tag, attrs = {}, children = []) {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) {
      if (v === undefined || v === null || v === false) continue;
      if (k === "class") node.className = v;
      else if (k === "text") node.textContent = String(v);
      else if (k.startsWith("on") && typeof v === "function") {
        node.addEventListener(k.slice(2).toLowerCase(), v);
      } else {
        node.setAttribute(k, String(v));
      }
    }
    for (const child of Array.isArray(children) ? children : [children]) {
      if (child === undefined || child === null || child === false) continue;
      node.appendChild(typeof child === "string" ? document.createTextNode(child) : child);
    }
    return node;
  }

  // Safe lightweight Markdown -> DOM renderer (headings, fenced code, lists, inline code/bold/links).
  function renderMarkdownDom(markdownText) {
    const root = el("div", { class: "md" });
    const text = String(markdownText || "");
    if (!text.trim()) return root;

    const lines = text.replace(/\r\n/g, "\n").split("\n");
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (line.trim().startsWith("```")) {
        const lang = line.trim().slice(3).trim() || "text";
        const codeLines = [];
        i += 1;
        while (i < lines.length && !lines[i].trim().startsWith("```")) {
          codeLines.push(lines[i]);
          i += 1;
        }
        i += 1; // skip closing fence
        const codeText = codeLines.join("\n");
        const copyBtn = el("button", {
          type: "button",
          class: "ghost sm",
          text: "复制",
          onClick: () => {
            if (navigator.clipboard) {
              navigator.clipboard.writeText(codeText).then(() => {
                copyBtn.textContent = "已复制";
                setTimeout(() => { copyBtn.textContent = "复制"; }, 1200);
              }).catch(() => {});
            }
          },
        });
        root.appendChild(
          el("div", { class: "code-wrap" }, [
            el("div", { class: "code-bar" }, [el("span", { class: "mono", text: lang }), copyBtn]),
            el("pre", {}, el("code", { text: codeText })),
          ])
        );
        continue;
      }

      const heading = line.match(/^(#{1,3})\s+(.+)$/);
      if (heading) {
        const tag = `h${heading[1].length}`;
        const h = el(tag);
        appendInlineMarkdown(h, heading[2]);
        root.appendChild(h);
        i += 1;
        continue;
      }

      if (/^\s*[-*]\s+/.test(line)) {
        const ul = el("ul");
        while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
          const li = el("li");
          appendInlineMarkdown(li, lines[i].replace(/^\s*[-*]\s+/, ""));
          ul.appendChild(li);
          i += 1;
        }
        root.appendChild(ul);
        continue;
      }

      if (!line.trim()) {
        i += 1;
        continue;
      }

      const paraLines = [];
      while (
        i < lines.length &&
        lines[i].trim() &&
        !lines[i].trim().startsWith("```") &&
        !/^(#{1,3})\s+/.test(lines[i]) &&
        !/^\s*[-*]\s+/.test(lines[i])
      ) {
        paraLines.push(lines[i]);
        i += 1;
      }
      const p = el("p");
      appendInlineMarkdown(p, paraLines.join("\n"));
      root.appendChild(p);
    }
    return root;
  }

  function appendInlineMarkdown(parent, text) {
    const tokenRe = /(`[^`]+`|\*\*[^*]+\*\*|\[[^\]]+\]\(https?:\/\/[^)\s]+\))/g;
    let last = 0;
    let m;
    while ((m = tokenRe.exec(text)) !== null) {
      if (m.index > last) {
        parent.appendChild(document.createTextNode(text.slice(last, m.index)));
      }
      const tok = m[0];
      if (tok.startsWith("`") && tok.endsWith("`")) {
        parent.appendChild(el("code", { text: tok.slice(1, -1) }));
      } else if (tok.startsWith("**") && tok.endsWith("**")) {
        parent.appendChild(el("strong", { text: tok.slice(2, -2) }));
      } else if (tok.startsWith("[")) {
        const lm = tok.match(/^\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)$/);
        if (lm) {
          parent.appendChild(
            el("a", {
              href: lm[2],
              target: "_blank",
              rel: "noopener noreferrer",
              text: lm[1],
            })
          );
        } else {
          parent.appendChild(document.createTextNode(tok));
        }
      }
      last = m.index + tok.length;
    }
    if (last < text.length) {
      parent.appendChild(document.createTextNode(text.slice(last)));
    }
  }

  function loadSavedSession() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      return raw ? JSON.parse(raw) : null;
    } catch {
      return null;
    }
  }

  function saveSession(sess) {
    if (!sess) {
      localStorage.removeItem(STORAGE_KEY);
    } else {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(sess));
    }
  }

  function statusLabel(status) {
    const map = {
      idle: "空闲",
      thinking: "思考中",
      streaming: "生成中",
      running_tools: "执行工具",
      pending_approval: "待审批",
      waiting_user_input: "待回复",
      plan_review: "方案评审",
      error: "失败",
      completed: "已完成",
    };
    return map[status] || status || "空闲";
  }

  function statusPillClass(status) {
    if (status === "pending_approval" || status === "waiting_user_input") return "pill warn";
    if (status === "error") return "pill danger";
    if (status === "streaming" || status === "thinking" || status === "running_tools") return "pill accent";
    return "pill";
  }

  const state = {
    pairMode: "relay",
    session: loadSavedSession(),
    ws: null,
    e2eeChannel: null,
    e2eeKeypair: null,
    hostOnline: false,
    authenticated: false,
    hostName: "QioQio Desktop",
    projects: [],
    threads: [],
    activeThreadId: null,
    activeSnapshot: null,
    activeChatTab: "timeline",
    reconnectTimer: null,
    reconnectAttempt: 0,
    pairPollTimer: null,
    reqSeq: 1,
    openDetails: new Set(),
    askSelections: new Map(),
  };

  function showBanner(text, kind = "info") {
    const b = $("global-banner");
    if (!text) {
      b.classList.add("hidden");
      b.textContent = "";
      return;
    }
    b.className = `banner ${kind}`;
    b.textContent = text;
  }

  function setConnPill(text, cls = "pill") {
    const p = $("conn-pill");
    p.textContent = text;
    p.className = cls;
  }

  function updateViewVisibility() {
    const paired = !!state.session;
    $("pair-view").classList.toggle("hidden", paired);
    $("threads-view").classList.toggle("hidden", !paired || !!state.activeThreadId);
    $("chat-view").classList.toggle("hidden", !paired || !state.activeThreadId);
    $("btn-refresh").classList.toggle("hidden", !paired);
    $("btn-logout").classList.toggle("hidden", !paired);
    const isRelay = state.session && state.session.mode === "relay";
    $("e2ee-pill").classList.toggle("hidden", !isRelay || !state.e2eeChannel);

    const canNotify = "Notification" in window && Notification.permission === "default";
    $("btn-notify").classList.toggle("hidden", !paired || !canNotify);

    if (state.session) {
      const modeTag = state.session.mode === "relay" ? "E2EE 中继" : "本地直连";
      $("host-title").textContent = state.hostName || "Desktop 对话线程";
      $("role-meta").textContent = `${modeTag} · 角色: ${state.session.role || "operator"} · 设备: ${state.session.deviceId || "-"}`;
      const isViewer = state.session.role === "viewer";
      $("btn-toggle-new").classList.toggle("hidden", isViewer);
      $("in-prompt").disabled = isViewer;
      $("btn-send").disabled = isViewer;
      $("in-prompt").placeholder = isViewer ? "当前为只读角色（Viewer），无法发送指令" : "发送追问到 Desktop 线程…";
    }
  }

  function setPairMode(mode) {
    state.pairMode = mode;
    $("tab-mode-relay").classList.toggle("active", mode === "relay");
    $("tab-mode-direct").classList.toggle("active", mode === "direct");
    $("relay-fields").classList.toggle("hidden", mode !== "relay");
    $("direct-fields").classList.toggle("hidden", mode !== "direct");
    $("pair-hint").textContent =
      mode === "relay"
        ? "使用手机扫描 Desktop「设置 → 网络」中的二维码即可自动填入参数并建立端到端加密通道（中继服务器无法解密任何内容）。"
        : "适用于同机或局域网 / Tailscale 直接访问宿主 Remote Hub 的场景。";
  }

  function nextReqId() {
    return `r-${state.reqSeq++}`;
  }

  async function sendMux(msg) {
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) return false;
    if (state.session && state.session.mode === "relay") {
      if (!state.e2eeChannel) return false;
      const env = await state.e2eeChannel.encryptJson(msg);
      state.ws.send(JSON.stringify({ relay: "forward", payload: env }));
      return true;
    }
    state.ws.send(JSON.stringify(msg));
    return true;
  }

  function clearTimers() {
    if (state.reconnectTimer) {
      clearTimeout(state.reconnectTimer);
      state.reconnectTimer = null;
    }
    if (state.pairPollTimer) {
      clearInterval(state.pairPollTimer);
      state.pairPollTimer = null;
    }
  }

  function closeSocket() {
    if (state.ws) {
      try { state.ws.onclose = null; state.ws.close(); } catch {}
      state.ws = null;
    }
    state.e2eeChannel = null;
    state.authenticated = false;
  }

  function logout(reason) {
    clearTimers();
    closeSocket();
    state.session = null;
    state.projects = [];
    state.threads = [];
    state.activeThreadId = null;
    state.activeSnapshot = null;
    saveSession(null);
    setConnPill("未连接", "pill");
    if (reason) showBanner(reason, "danger");
    else showBanner("");
    updateViewVisibility();
  }

  function scheduleReconnect() {
    if (!state.session) return;
    if (state.reconnectTimer) return;
    state.reconnectAttempt += 1;
    const delayMs = Math.min(1000 * Math.pow(1.6, Math.min(state.reconnectAttempt, 6)), 15000);
    setConnPill(`重连中 (${state.reconnectAttempt})`, "pill warn");
    state.reconnectTimer = setTimeout(() => {
      state.reconnectTimer = null;
      connectActiveSession();
    }, delayMs);
  }

  async function connectActiveSession() {
    if (!state.session) return;
    clearTimers();
    closeSocket();
    updateViewVisibility();

    if (state.session.mode === "relay") {
      await connectRelayAuthenticated();
    } else {
      await connectDirectAuthenticated();
    }
  }

  async function connectDirectAuthenticated() {
    setConnPill("连接中…", "pill");
    try {
      const res = await fetch("/api/remote/ws-ticket", {
        method: "POST",
        headers: { Authorization: `Bearer ${state.session.deviceToken}` },
      });
      if (res.status === 401) {
        logout("设备凭证已失效或已被桌面端吊销，请重新配对。");
        return;
      }
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const { ticket, role } = await res.json();
      if (role) {
        state.session.role = role;
        saveSession(state.session);
      }
      const proto = location.protocol === "https:" ? "wss:" : "ws:";
      const ws = new WebSocket(`${proto}//${location.host}/api/remote/v2/ws?ticket=${encodeURIComponent(ticket)}`);
      state.ws = ws;
      ws.onopen = () => {
        state.reconnectAttempt = 0;
        showBanner("");
        setConnPill("已连接", "pill ok");
      };
      ws.onmessage = (ev) => {
        try {
          handleServerMux(JSON.parse(ev.data));
        } catch {}
      };
      ws.onclose = () => {
        state.authenticated = false;
        updateViewVisibility();
        scheduleReconnect();
      };
    } catch (err) {
      showBanner(`连接宿主失败: ${err.message}`, "warn");
      scheduleReconnect();
    }
  }

  async function connectRelayAuthenticated() {
    if (!window.QioE2ee) {
      showBanner("E2EE 模块未加载，请刷新页面。", "danger");
      return;
    }
    setConnPill("连接 E2EE 中继…", "pill");
    const peerId = window.QioE2ee.randomPeerId();
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const wsUrl = `${proto}//${location.host}/relay/v2/${encodeURIComponent(state.session.hostId)}?role=client&peer_id=${encodeURIComponent(peerId)}`;
    const ws = new WebSocket(wsUrl);
    state.ws = ws;

    const startHandshake = async () => {
      try {
        state.e2eeKeypair = await window.QioE2ee.generateKeypair();
        ws.send(
          JSON.stringify({
            relay: "forward",
            payload: {
              e2ee_handshake: "client_hello",
              mode: "device",
              device_id: state.session.deviceId,
              client_pub_b64: state.e2eeKeypair.publicB64,
            },
          })
        );
      } catch (err) {
        showBanner(err.message || "浏览器 WebCrypto 不可用（请使用 HTTPS）", "danger");
      }
    };

    ws.onmessage = async (ev) => {
      let wire;
      try { wire = JSON.parse(ev.data); } catch { return; }

      if (wire.relay === "host_online") {
        state.hostOnline = true;
        showBanner("");
        setConnPill("E2EE 握手中…", "pill accent");
        await startHandshake();
        return;
      }
      if (wire.relay === "host_offline") {
        state.hostOnline = false;
        state.e2eeChannel = null;
        state.authenticated = false;
        setConnPill("宿主机离线", "pill warn");
        showBanner("桌面端当前未连接中继，上线后将自动加密恢复连接。", "info");
        updateViewVisibility();
        return;
      }
      if (wire.relay === "error") {
        showBanner(`中继提示: ${wire.message || wire.code}`, "danger");
        return;
      }
      if (wire.relay !== "forward" || !wire.payload) return;

      const payload = wire.payload;
      if (payload.e2ee_handshake === "host_hello") {
        try {
          const psk = await window.QioE2ee.sha256Bytes(state.session.deviceToken);
          state.e2eeChannel = await window.QioE2ee.deriveChannel(
            state.e2eeKeypair,
            payload.host_pub_b64,
            state.session.hostId,
            window.QioE2ee.ROLE_CLIENT,
            psk
          );
          updateViewVisibility();
          await sendMux({ type: "auth_verify", device_token: state.session.deviceToken });
        } catch (err) {
          showBanner(`E2EE 密钥协商失败: ${err.message}`, "danger");
        }
        return;
      }
      if (payload.e2ee_handshake === "reject") {
        logout("设备已被桌面端吊销或无效，请重新扫码配对。");
        return;
      }

      if (!state.e2eeChannel) return;
      try {
        const msg = await state.e2eeChannel.decryptJson(payload);
        handleServerMux(msg);
      } catch (err) {
        showBanner(`E2EE 密文校验失败，已断开连接: ${err.message}`, "danger");
        closeSocket();
        scheduleReconnect();
      }
    };

    ws.onclose = () => {
      state.e2eeChannel = null;
      state.authenticated = false;
      updateViewVisibility();
      scheduleReconnect();
    };
  }

  function handleServerMux(msg) {
    if (!msg || !msg.type) return;
    switch (msg.type) {
      case "auth_ok":
        state.authenticated = true;
        state.reconnectAttempt = 0;
        state.hostName = msg.host_name || "QioQio Desktop";
        if (state.session && msg.role) {
          state.session.role = msg.role;
          saveSession(state.session);
        }
        showBanner("");
        setConnPill(state.session && state.session.mode === "relay" ? "E2EE 已连接" : "已连接", "pill ok");
        updateViewVisibility();
        sendMux({ type: "list_projects", req_id: nextReqId() });
        sendMux({ type: "list_threads", req_id: nextReqId() });
        if (state.activeThreadId) {
          sendMux({ type: "subscribe_thread", req_id: nextReqId(), thread_id: state.activeThreadId, last_revision: 0 });
        }
        break;
      case "projects":
        state.projects = msg.projects || [];
        renderProjectSelect();
        break;
      case "threads":
        state.threads = msg.threads || [];
        renderThreadsList();
        break;
      case "thread_created":
        if (msg.thread) {
          state.activeThreadId = msg.thread.id;
          $("new-thread-box").classList.add("hidden");
          $("in-new-prompt").value = "";
          updateViewVisibility();
        }
        break;
      case "thread_snapshot":
        if (msg.snapshot) {
          state.activeSnapshot = msg.snapshot;
          if (!state.activeThreadId) state.activeThreadId = msg.snapshot.thread.id;
          renderThreadDetail();
        }
        break;
      case "notice":
        if (msg.kind === "approval_needed") {
          showBanner("Desktop 有新的待审批操作，请查看并确认。", "warn");
          if (document.hidden && "Notification" in window && Notification.permission === "granted") {
            try {
              new Notification("QioQio 待审批提醒", { body: msg.message || "桌面端有操作等待你的审批" });
            } catch {}
          }
        }
        break;
      case "error":
        if (msg.code === "unauthorized") {
          logout("认证失效或设备已被吊销，请重新配对。");
        } else {
          showBanner(`[${msg.code}] ${msg.message}`, "danger");
        }
        break;
      default:
        break;
    }
  }

  async function startPairingFlow() {
    clearTimers();
    closeSocket();
    $("pair-confirm-wrap").classList.add("hidden");
    const deviceName = $("in-device-name").value.trim() || defaultDeviceName();
    const requestedRole = $("in-role").value || "operator";

    if (state.pairMode === "direct") {
      const pairId = $("in-direct-pair-id").value.trim();
      if (!pairId) { $("pair-status").textContent = "请输入配对 ID"; return; }
      $("pair-status").textContent = "正在申请直连配对…";
      try {
        const res = await fetch("/api/remote/pair/claim", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ pair_id: pairId, device_name: deviceName, requested_role: requestedRole }),
        });
        const data = await res.json();
        if (!res.ok) { $("pair-status").textContent = `失败: ${data.error || res.status}`; return; }
        $("pair-confirm-code").textContent = data.confirm_code;
        $("pair-confirm-wrap").classList.remove("hidden");
        $("pair-status").textContent = "等待桌面端批准…";
        state.pairPollTimer = setInterval(async () => {
          const pRes = await fetch(`/api/remote/pair/poll?pair_id=${encodeURIComponent(pairId)}&poll_secret=${encodeURIComponent(data.poll_secret)}`);
          const pData = await pRes.json();
          if (pData.status === "approved") {
            clearTimers();
            state.session = {
              mode: "direct",
              deviceId: pData.device_id,
              deviceToken: pData.device_token,
              role: pData.role,
            };
            saveSession(state.session);
            $("pair-confirm-wrap").classList.add("hidden");
            $("pair-status").textContent = "";
            await connectActiveSession();
          } else if (pData.status === "rejected" || pData.status === "expired") {
            clearTimers();
            $("pair-status").textContent = pData.status === "rejected" ? "桌面端已拒绝配对" : "配对码已过期";
          }
        }, 1200);
      } catch (err) {
        $("pair-status").textContent = `请求失败: ${err.message}`;
      }
      return;
    }

    // Zero-knowledge E2EE Relay v2 pairing flow.
    const hostId = $("in-host-id").value.trim();
    const pairId = $("in-relay-pair-id").value.trim();
    const bootstrapHex = $("in-bootstrap-secret").value.trim();
    if (!hostId || !pairId || !bootstrapHex) {
      $("pair-status").textContent = "请扫码或填写完整的 Host ID、配对 ID 与引导密钥";
      return;
    }
    let bsBytes;
    try {
      bsBytes = window.QioE2ee.hexToBytes(bootstrapHex);
      if (bsBytes.length !== 32) throw new Error("引导密钥须为 64 位十六进制");
    } catch (err) {
      $("pair-status").textContent = err.message;
      return;
    }

    $("pair-status").textContent = "正在连接 E2EE 中继并协商密钥…";
    const peerId = window.QioE2ee.randomPeerId();
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const wsUrl = `${proto}//${location.host}/relay/v2/${encodeURIComponent(hostId)}?role=client&peer_id=${encodeURIComponent(peerId)}`;
    const ws = new WebSocket(wsUrl);
    state.ws = ws;
    let pollSecret = null;

    ws.onmessage = async (ev) => {
      let wire;
      try { wire = JSON.parse(ev.data); } catch { return; }
      if (wire.relay === "host_offline") {
        $("pair-status").textContent = "桌面端未连接此中继，请先在桌面端开启并连接中继";
        return;
      }
      if (wire.relay === "host_online") {
        try {
          state.e2eeKeypair = await window.QioE2ee.generateKeypair();
          ws.send(
            JSON.stringify({
              relay: "forward",
              payload: {
                e2ee_handshake: "client_hello",
                mode: "pair",
                pair_id: pairId,
                client_pub_b64: state.e2eeKeypair.publicB64,
              },
            })
          );
        } catch (err) {
          $("pair-status").textContent = err.message || "WebCrypto 不可用（需 HTTPS）";
        }
        return;
      }
      if (wire.relay !== "forward" || !wire.payload) return;

      const payload = wire.payload;
      if (payload.e2ee_handshake === "reject") {
        $("pair-status").textContent = `桌面端拒绝握手: ${payload.message || payload.code}`;
        closeSocket();
        return;
      }
      if (payload.e2ee_handshake === "host_hello") {
        try {
          state.e2eeChannel = await window.QioE2ee.deriveChannel(
            state.e2eeKeypair,
            payload.host_pub_b64,
            hostId,
            window.QioE2ee.ROLE_CLIENT,
            bsBytes
          );
          const env = await state.e2eeChannel.encryptJson({
            type: "pair_claim",
            pair_id: pairId,
            device_name: deviceName,
            requested_role: requestedRole,
          });
          ws.send(JSON.stringify({ relay: "forward", payload: env }));
        } catch (err) {
          $("pair-status").textContent = `E2EE 握手失败: ${err.message}`;
        }
        return;
      }
      if (!state.e2eeChannel) return;

      let msg;
      try {
        msg = await state.e2eeChannel.decryptJson(payload);
      } catch (err) {
        $("pair-status").textContent = `密文解密失败（请确认引导密钥匹配）: ${err.message}`;
        closeSocket();
        return;
      }

      if (msg.type === "pair_claimed") {
        pollSecret = msg.poll_secret;
        $("pair-confirm-code").textContent = msg.confirm_code;
        $("pair-confirm-wrap").classList.remove("hidden");
        $("pair-status").textContent = "E2EE 通道已建立，等待桌面端批准…";
        state.pairPollTimer = setInterval(async () => {
          if (!state.e2eeChannel || !pollSecret || !ws || ws.readyState !== WebSocket.OPEN) return;
          const pollEnv = await state.e2eeChannel.encryptJson({
            type: "pair_poll",
            pair_id: pairId,
            poll_secret: pollSecret,
          });
          ws.send(JSON.stringify({ relay: "forward", payload: pollEnv }));
        }, 1200);
      } else if (msg.type === "pair_poll_result" && msg.outcome) {
        const out = msg.outcome;
        if (out.status === "approved") {
          clearTimers();
          closeSocket();
          $("in-bootstrap-secret").value = "";
          state.session = {
            mode: "relay",
            hostId,
            deviceId: out.device_id,
            deviceToken: out.device_token,
            role: out.role,
          };
          saveSession(state.session);
          $("pair-confirm-wrap").classList.add("hidden");
          $("pair-status").textContent = "";
          await connectActiveSession();
        } else if (out.status === "rejected" || out.status === "expired") {
          clearTimers();
          closeSocket();
          $("pair-status").textContent = out.status === "rejected" ? "桌面端已拒绝配对" : "配对码已过期";
        }
      } else if (msg.type === "error") {
        $("pair-status").textContent = `配对失败: ${msg.message}`;
      }
    };
    ws.onerror = () => {
      $("pair-status").textContent = "无法连接到中继 WebSocket";
    };
  }

  function renderProjectSelect() {
    const sel = $("in-new-project");
    sel.innerHTML = "";
    sel.appendChild(el("option", { value: "", text: "无项目（临时会话）" }));
    for (const p of state.projects) {
      sel.appendChild(el("option", { value: p.id, text: `${p.name} (${p.default_branch || "main"})` }));
    }
  }

  function renderThreadsList() {
    const container = $("threads-list");
    container.innerHTML = "";
    if (!state.threads.length) {
      container.appendChild(
        el("div", {
          class: "card muted",
          text: "桌面端暂无活跃对话线程，点击右上角「+ 新建对话」即可远程启动。",
        })
      );
      return;
    }
    for (const t of state.threads) {
      const badges = [
        el("span", { class: statusPillClass(t.status), text: statusLabel(t.status) }),
      ];
      if (t.pending_approval_count > 0) {
        badges.push(el("span", { class: "pill warn", text: `待审批 ${t.pending_approval_count}` }));
      }
      if (t.diff_added > 0 || t.diff_removed > 0) {
        badges.push(el("span", { class: "pill mono", text: `+${t.diff_added} -${t.diff_removed}` }));
      }
      const card = el(
        "button",
        {
          type: "button",
          class: "thread-item",
          onClick: () => openThread(t.id),
        },
        [
          el("div", { class: "row-between" }, [
            el("span", { class: "thread-title grow", text: t.title || "未命名对话" }),
            el("span", { class: "muted", text: t.updated_at || "" }),
          ]),
          el("div", { class: "row-between" }, [
            el("span", {
              class: "muted",
              text: `${t.project_name} · ${t.agent_backend} · ${t.model_id}`,
            }),
            el("div", { class: "row" }, badges),
          ]),
        ]
      );
      container.appendChild(card);
    }
  }

  function openThread(threadId) {
    state.activeThreadId = threadId;
    state.activeSnapshot = null;
    state.activeChatTab = "timeline";
    updateChatTabUI();
    updateViewVisibility();
    $("timeline").innerHTML = "";
    $("timeline").appendChild(el("div", { class: "muted", text: "正在同步线程内容…" }));
    sendMux({ type: "subscribe_thread", req_id: nextReqId(), thread_id: threadId, last_revision: 0 });
  }

  function updateChatTabUI() {
    const isDiff = state.activeChatTab === "diff";
    $("tab-chat-timeline").classList.toggle("active", !isDiff);
    $("tab-chat-diff").classList.toggle("active", isDiff);
    $("timeline").classList.toggle("hidden", isDiff);
    $("diff-pane").classList.toggle("hidden", !isDiff);
  }

  function renderThreadDetail() {
    const snap = state.activeSnapshot;
    if (!snap) return;
    const t = snap.thread;
    $("chat-title").textContent = t.title || "对话";
    $("chat-subtitle").textContent = `${t.project_name} · ${t.agent_backend} · ${t.model_id} · ${statusLabel(t.status)}`;
    const diffCount = (snap.diffs || []).length;
    $("tab-chat-diff").textContent = diffCount > 0 ? `Diff (${diffCount})` : "Diff";
    const canInteract = state.session && state.session.role !== "viewer";
    $("btn-cancel-turn").classList.toggle("hidden", !t.is_streaming || !canInteract);
    $("btn-compact").classList.toggle("hidden", !canInteract);

    renderTimeline(snap.timeline || [], t.id);
    renderDiffs(snap.diffs || []);
  }

  function renderTimeline(items, threadId) {
    const tl = $("timeline");
    const wasNearBottom = tl.scrollHeight - tl.scrollTop - tl.clientHeight < 72;
    tl.innerHTML = "";
    if (!items.length) {
      tl.appendChild(el("div", { class: "card muted", text: "此对话还没有消息，在下方输入指令即可开始。" }));
      return;
    }

    const canInteract = state.session && state.session.role !== "viewer";
    const isAdmin = state.session && state.session.role === "admin";

    for (const item of items) {
      if (item.kind === "user_message") {
        tl.appendChild(
          el("div", { class: "msg user" }, [
            el("div", { class: "msg-head" }, [
              el("span", { text: "你" }),
              el("span", { text: item.timestamp || "" }),
            ]),
            el("div", { style: "white-space:pre-wrap", text: item.text }),
          ])
        );
      } else if (item.kind === "assistant_turn") {
        const body = [];
        const label = item.agent_backend ? `${item.agent_backend} · ${item.model_id}` : item.model_id;
        body.push(
          el("div", { class: "msg-head" }, [
            el("span", { text: label }),
            el("span", {
              text: item.is_streaming
                ? "生成中…"
                : item.duration_ms > 0
                  ? `${(item.duration_ms / 1000).toFixed(1)}s`
                  : "",
            }),
          ])
        );

        if (item.thinking_text) {
          const detKey = `think-${item.id}`;
          const det = el("details", { class: "disclosure", open: state.openDetails.has(detKey) }, [
            el("summary", {
              text: item.thinking_active
                ? "正在思考…"
                : `思考过程 (${(item.thinking_duration_ms / 1000).toFixed(1)}s)`,
            }),
            el("div", { class: "disclosure-body", text: item.thinking_text }),
          ]);
          det.addEventListener("toggle", () => {
            if (det.open) state.openDetails.add(detKey);
            else state.openDetails.delete(detKey);
          });
          body.push(det);
        }

        if (item.work_log && item.work_log.length) {
          const detKey = `tools-${item.id}`;
          const rows = item.work_log.map((w) => {
            const inner = [
              el("div", { class: "tool-row" }, [
                el("span", { class: "mono", text: `${w.kind}: ${w.target || w.title}` }),
                el("span", { class: "pill", text: w.status }),
              ]),
            ];
            if (w.detail_output) {
              inner.push(el("div", { class: "disclosure-body mono", text: w.detail_output }));
            }
            return el("div", {}, inner);
          });
          const det = el("details", { class: "disclosure", open: state.openDetails.has(detKey) }, [
            el("summary", { text: `工具执行 (${item.work_log.length} 步)` }),
            el("div", { style: "margin-top:6px" }, rows),
          ]);
          det.addEventListener("toggle", () => {
            if (det.open) state.openDetails.add(detKey);
            else state.openDetails.delete(detKey);
          });
          body.push(det);
        }

        if (item.markdown) {
          body.push(renderMarkdownDom(item.markdown));
        } else if (item.is_streaming) {
          body.push(el("div", { class: "muted", text: "正在等待模型输出…" }));
        }
        tl.appendChild(el("div", { class: "msg assistant" }, body));
      } else if (item.kind === "approval_card") {
        const cls = item.high_risk ? "msg approval high-risk" : "msg approval";
        const children = [
          el("div", { class: "row-between" }, [
            el("strong", {
              text: `${item.high_risk ? "高危审批" : "操作审批"} · ${item.tool_name}`,
            }),
            el("span", {
              class: item.resolution ? "pill" : item.high_risk ? "pill danger" : "pill warn",
              text: item.resolution ? `已处理 (${item.resolution})` : "待确认",
            }),
          ]),
          el("div", { class: "mono", style: "margin-top:6px;font-size:12.5px", text: item.target }),
        ];
        if (item.reason) {
          children.push(el("div", { class: "muted", style: "margin-top:4px", text: item.reason }));
        }
        if (item.preview) {
          children.push(
            el("pre", {
              class: "disclosure-body mono",
              style: "margin-top:6px;padding:8px;border-radius:8px;background:var(--qio-canvas)",
              text: item.preview,
            })
          );
        }
        if (!item.resolution && canInteract) {
          const btns = [];
          const canApproveThis = !item.high_risk || isAdmin;
          btns.push(
            el("button", {
              type: "button",
              class: "sm",
              disabled: !canApproveThis,
              text: canApproveThis ? "允许本次" : "需 Admin 角色批准",
              onClick: () =>
                sendMux({
                  type: "resolve_approval",
                  req_id: nextReqId(),
                  thread_id: threadId,
                  card_id: item.id,
                  decision: "allow_once",
                }),
            })
          );
          if (item.supports_session && canApproveThis) {
            btns.push(
              el("button", {
                type: "button",
                class: "sec sm",
                text: "本会话允许",
                onClick: () =>
                  sendMux({
                    type: "resolve_approval",
                    req_id: nextReqId(),
                    thread_id: threadId,
                    card_id: item.id,
                    decision: "allow_session",
                  }),
              })
            );
          }
          btns.push(
            el("button", {
              type: "button",
              class: "danger sm",
              text: "拒绝",
              onClick: () =>
                sendMux({
                  type: "resolve_approval",
                  req_id: nextReqId(),
                  thread_id: threadId,
                  card_id: item.id,
                  decision: "deny",
                }),
            })
          );
          children.push(el("div", { class: "row", style: "margin-top:8px" }, btns));
        }
        tl.appendChild(el("div", { class: cls }, children));
      } else if (item.kind === "ask_user_card") {
        const selected = state.askSelections.get(item.id) || new Set(item.selected_ids || []);
        state.askSelections.set(item.id, selected);
        const children = [
          el("strong", { text: item.question }),
          el(
            "div",
            { class: "row", style: "margin-top:8px" },
            (item.options || []).map((opt) =>
              el("button", {
                type: "button",
                class: `option-chip${selected.has(opt.id) ? " selected" : ""}`,
                disabled: item.submitted || !canInteract,
                text: opt.label,
                onClick: () => {
                  if (!item.multi_select) selected.clear();
                  if (selected.has(opt.id)) selected.delete(opt.id);
                  else selected.add(opt.id);
                  renderThreadDetail();
                },
              })
            )
          ),
        ];
        if (!item.submitted && canInteract) {
          const noteInput = el("input", {
            placeholder: "补充说明（可选）",
            value: item.custom_note || "",
            style: "margin-top:8px",
          });
          const submitBtn = el("button", {
            type: "button",
            class: "sm",
            style: "margin-top:8px",
            text: "提交回复",
            onClick: () =>
              sendMux({
                type: "answer_question",
                req_id: nextReqId(),
                thread_id: threadId,
                card_id: item.id,
                selected_ids: Array.from(selected),
                custom_note: noteInput.value.trim(),
              }),
          });
          children.push(noteInput, submitBtn);
        } else if (item.submitted) {
          children.push(el("div", { class: "muted", style: "margin-top:6px", text: "已提交回复" }));
        }
        tl.appendChild(el("div", { class: "msg approval" }, children));
      } else if (item.kind === "proposed_plan_card") {
        tl.appendChild(
          el("div", { class: "msg assistant" }, [
            el("div", { class: "msg-head" }, [
              el("strong", { text: item.title || "执行方案" }),
              el("span", { class: "pill", text: item.status }),
            ]),
            renderMarkdownDom(item.markdown),
          ])
        );
      } else if (item.kind === "context_compaction") {
        tl.appendChild(
          el("div", { class: "card muted", style: "padding:10px 12px" }, [
            el("strong", {
              text: `上下文已压缩 (${item.before_messages} → ${item.after_messages} 条消息)`,
            }),
            el("div", { text: item.summary || "" }),
          ])
        );
      } else if (item.kind === "error_banner" && !item.dismissed) {
        tl.appendChild(
          el("div", { class: "msg error" }, [
            el("strong", { text: item.title }),
            el("div", { style: "margin-top:4px;white-space:pre-wrap", text: item.detail }),
          ])
        );
      }
    }

    if (wasNearBottom) {
      tl.scrollTop = tl.scrollHeight;
    }
  }

  function renderDiffs(files) {
    const pane = $("diff-pane");
    pane.innerHTML = "";
    if (!files.length) {
      pane.appendChild(el("div", { class: "card muted", text: "当前工作区暂无未提交变更。" }));
      return;
    }
    for (const f of files) {
      const hunkEls = [];
      for (const h of f.hunks || []) {
        hunkEls.push(el("div", { class: "diff-hunk mono", text: h.header }));
        for (const l of h.lines || []) {
          const prefix = l.kind === "add" ? "+" : l.kind === "del" ? "-" : " ";
          hunkEls.push(
            el("div", {
              class: `diff-line ${l.kind}`,
              text: `${prefix}${l.content}`,
            })
          );
        }
      }
      pane.appendChild(
        el("details", { class: "diff-file", open: files.length <= 3 }, [
          el("summary", {}, [
            el("span", { class: "mono", text: `[${f.status}] ${f.path}` }),
            el("span", { class: "pill mono", text: `+${f.added} -${f.removed}` }),
          ]),
          el("div", { class: "diff-lines" }, hunkEls),
        ])
      );
    }
  }

  function defaultDeviceName() {
    const ua = navigator.userAgent || "";
    if (/iPhone/i.test(ua)) return "iPhone Safari";
    if (/iPad/i.test(ua)) return "iPad Safari";
    if (/Android/i.test(ua)) return "Android Mobile";
    return "Web Companion";
  }

  function parseInitialUrlParams() {
    // Prefer secret-safe URL #fragment (`#v=2&h=...&p=...&bs=...`) for E2EE Relay QR codes.
    const rawHash = (location.hash || "").replace(/^#/, "");
    if (rawHash.includes("v=2") || rawHash.includes("bs=")) {
      const params = new URLSearchParams(rawHash);
      const h = params.get("h");
      const p = params.get("p");
      const bs = params.get("bs");
      if (h && p && bs) {
        setPairMode("relay");
        $("in-host-id").value = h;
        $("in-relay-pair-id").value = p;
        $("in-bootstrap-secret").value = bs;
        // Strip bootstrap secret from browser address bar & history immediately.
        try { history.replaceState(null, "", location.pathname); } catch {}
        return;
      }
    }
    const queryPair = new URLSearchParams(location.search).get("pair");
    if (queryPair) {
      setPairMode("direct");
      $("in-direct-pair-id").value = queryPair;
      return;
    }
    // Auto-detect whether served by local loopback RemoteHub vs public Relay.
    const isLocal = location.hostname === "127.0.0.1" || location.hostname === "localhost";
    setPairMode(isLocal ? "direct" : "relay");
  }

  // Event bindings
  $("tab-mode-relay").onclick = () => setPairMode("relay");
  $("tab-mode-direct").onclick = () => setPairMode("direct");
  $("btn-pair").onclick = startPairingFlow;
  $("btn-logout").onclick = () => logout("");
  $("btn-refresh").onclick = () => {
    sendMux({ type: "list_projects", req_id: nextReqId() });
    sendMux({ type: "list_threads", req_id: nextReqId() });
    if (state.activeThreadId) {
      sendMux({ type: "subscribe_thread", req_id: nextReqId(), thread_id: state.activeThreadId, last_revision: 0 });
    }
  };
  $("btn-notify").onclick = () => {
    if ("Notification" in window) {
      Notification.requestPermission().then(() => updateViewVisibility()).catch(() => {});
    }
  };
  $("btn-toggle-new").onclick = () => $("new-thread-box").classList.toggle("hidden");
  $("btn-cancel-new").onclick = () => $("new-thread-box").classList.add("hidden");
  $("btn-create-thread").onclick = () => {
    const projectId = $("in-new-project").value || null;
    const initialPrompt = $("in-new-prompt").value.trim() || null;
    sendMux({
      type: "create_thread",
      req_id: nextReqId(),
      project_id: projectId,
      title: null,
      initial_prompt: initialPrompt,
    });
  };
  $("btn-back").onclick = () => {
    state.activeThreadId = null;
    state.activeSnapshot = null;
    sendMux({ type: "unsubscribe_thread" });
    updateViewVisibility();
    sendMux({ type: "list_threads", req_id: nextReqId() });
  };
  $("tab-chat-timeline").onclick = () => { state.activeChatTab = "timeline"; updateChatTabUI(); };
  $("tab-chat-diff").onclick = () => { state.activeChatTab = "diff"; updateChatTabUI(); };
  $("btn-cancel-turn").onclick = () => {
    if (state.activeThreadId) {
      sendMux({ type: "cancel_turn", req_id: nextReqId(), thread_id: state.activeThreadId });
    }
  };
  $("btn-compact").onclick = () => {
    if (state.activeThreadId) {
      sendMux({ type: "compact_thread", req_id: nextReqId(), thread_id: state.activeThreadId });
    }
  };

  function submitPrompt() {
    const text = $("in-prompt").value.trim();
    if (!text || !state.activeThreadId) return;
    $("in-prompt").value = "";
    sendMux({
      type: "send_prompt",
      req_id: nextReqId(),
      thread_id: state.activeThreadId,
      prompt: text,
    });
  }
  $("btn-send").onclick = submitPrompt;
  $("in-prompt").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submitPrompt();
    }
  });

  // Immediately recover socket when returning from phone screen lock / background tab.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && state.session && (!state.ws || state.ws.readyState !== WebSocket.OPEN)) {
      state.reconnectAttempt = 0;
      connectActiveSession();
    }
  });

  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/sw.js").catch(() => {});
  }

  parseInitialUrlParams();
  updateViewVisibility();
  if (state.session) {
    connectActiveSession();
  }
})();

/**
 * QioQio 网页协作扩展 Content Script：
 * - 首轮发送前在用户主动按下 Enter/点击发送时自动附带能力声明（不劫持页面 fetch/XHR，走浏览器原生发包与原生 PoW）；
 * - 监听最新助手消息，待流式输出彻底结束且 `<<<QIOQIO_TOOL_CALL>>>` 块完整闭合后，自动委托后台调用本地工具；
 * - 对接策略/审批门禁：无需审批的工具自动执行后原生回填并发送（限连续最多 8 轮）；需审批操作在右下角轻量浮窗一键确认；
 * - Shadow DOM 隔离的轻量 HUD，不干扰原站排版。
 */
(() => {
  const CONTENT_INSTANCE_ID = "qioqio-content-v3";
  if (window.__QIOQIO_CONTENT_ID__ === CONTENT_INSTANCE_ID) {
    window.dispatchEvent(new CustomEvent("qioqio-refresh-context"));
    return;
  }
  window.__QIOQIO_CONTENT_ID__ = CONTENT_INSTANCE_ID;

  const existingHud = document.getElementById("qioqio-page-hud");
  if (existingHud) existingHud.remove();

  const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
  const TOOL_CALL_END = "<<<END_QIOQIO_TOOL_CALL>>>";
  const TOOL_RESULT_START = "<<<QIOQIO_TOOL_RESULT>>>";
  const PROTOCOL_VERSION = "qioqio.tool.v1";
  const CAPABILITY_PREAMBLE_MARKER = "[QioQio Dynamic Capabilities";
  const MAX_CONSECUTIVE_AUTO_TURNS = 8;
  const HOST = window.location.hostname.toLowerCase();

  let pageContext = {
    connected: false,
    loggedIn: false,
    prefs: {
      autoInjectOnFirstTurn: true,
      autoExecuteCalls: true,
      autoSendResults: true,
    },
    selectedToolsCount: 0,
    selectedSkillsCount: 0,
    preamble: "",
    pendingApprovals: [],
  };

  let hudState = {
    expanded: false,
    status: "idle", // idle | running | approval | error
    message: "",
    runningTool: "",
    pendingApprovals: [],
    pendingManualTurn: null, // { turnKey, calls, siteDomain }
    pendingDeliveryText: "",
  };

  let isDispatchingProgrammaticSend = false;
  let consecutiveAutoTurns = 0;
  let lastTurnSignature = "";
  let settleTimer = null;
  const injectedPaths = new Set();
  const processedTurnKeys = new Set();

  function currentSite() {
    if (HOST === "chat.deepseek.com" || HOST.endsWith(".deepseek.com")) {
      return { siteId: "deepseek", siteDomain: "chat.deepseek.com", label: "DeepSeek" };
    }
    if (HOST === "chatgpt.com" || HOST === "chat.openai.com" || HOST.endsWith(".chatgpt.com")) {
      return { siteId: "chatgpt", siteDomain: "chatgpt.com", label: "ChatGPT" };
    }
    if (HOST === "gemini.google.com") {
      return { siteId: "gemini", siteDomain: "gemini.google.com", label: "Gemini" };
    }
    return { siteId: "unknown", siteDomain: HOST, label: HOST };
  }

  function assistantMessageNodes() {
    const { siteId } = currentSite();
    if (siteId === "deepseek") {
      return Array.from(
        document.querySelectorAll(
          ".ds-markdown, [class*='ds-markdown'], [data-message-author-role='assistant']",
        ),
      );
    }
    if (siteId === "chatgpt") {
      return Array.from(
        document.querySelectorAll(
          "[data-message-author-role='assistant'] .markdown, [data-message-author-role='assistant']",
        ),
      );
    }
    if (siteId === "gemini") {
      return Array.from(
        document.querySelectorAll(
          "model-response message-content, .model-response-text, message-content",
        ),
      );
    }
    return [];
  }

  function extractLatestAssistantTurn() {
    const nodes = assistantMessageNodes();
    if (nodes.length > 0) {
      const last = nodes[nodes.length - 1];
      return {
        text: (last?.innerText || last?.textContent || "").trim(),
        nodeCount: nodes.length,
      };
    }
    const main = document.querySelector("main") || document.body;
    const text = (main?.innerText || "").trim();
    return { text: text.slice(-16000), nodeCount: 0 };
  }

  function extractRecentAssistantText() {
    const nodes = assistantMessageNodes();
    const texts = nodes
      .map((el) => (el?.innerText || el?.textContent || "").trim())
      .filter(Boolean);
    if (texts.length > 0) {
      return texts.slice(-6).join("\n\n");
    }
    const main = document.querySelector("main") || document.body;
    return ((main?.innerText || "").trim()).slice(-16000);
  }

  function stripOptionalCodeFence(raw) {
    const trimmed = String(raw || "").trim();
    const fenceMatch = trimmed.match(/^```[a-zA-Z0-9_-]*\s*\n([\s\S]*?)\n```$/);
    return fenceMatch ? fenceMatch[1].trim() : trimmed;
  }

  function parseToolCallsFromText(text) {
    if (!text || typeof text !== "string") return [];
    const calls = [];
    const seenKeys = new Set();
    let cursor = 0;

    while (cursor < text.length) {
      const startIdx = text.indexOf(TOOL_CALL_START, cursor);
      if (startIdx === -1) break;
      const bodyStart = startIdx + TOOL_CALL_START.length;
      const endIdx = text.indexOf(TOOL_CALL_END, bodyStart);
      if (endIdx === -1) break;

      const rawBody = text.slice(bodyStart, endIdx);
      cursor = endIdx + TOOL_CALL_END.length;

      const jsonText = stripOptionalCodeFence(rawBody);
      if (!jsonText) continue;

      let parsed;
      try {
        parsed = JSON.parse(jsonText);
      } catch {
        continue;
      }
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
      if (parsed.protocol && parsed.protocol !== PROTOCOL_VERSION) continue;
      const name = typeof parsed.name === "string" ? parsed.name.trim() : "";
      if (!name) continue;

      const id =
        typeof parsed.id === "string" && parsed.id.trim()
          ? parsed.id.trim()
          : `call_${calls.length + 1}`;
      const args =
        parsed.arguments && typeof parsed.arguments === "object" && !Array.isArray(parsed.arguments)
          ? parsed.arguments
          : {};

      const dedupeKey = `${id}::${name}::${JSON.stringify(args)}`;
      if (seenKeys.has(dedupeKey)) continue;
      seenKeys.add(dedupeKey);

      calls.push({ id, name, arguments: args, raw: jsonText });
    }
    return calls;
  }

  function hasCompletedToolCalls(text) {
    if (!text || typeof text !== "string" || !text.includes(TOOL_CALL_START)) {
      return false;
    }
    let cursor = 0;
    let count = 0;
    while (cursor < text.length) {
      const startIdx = text.indexOf(TOOL_CALL_START, cursor);
      if (startIdx === -1) break;
      const bodyStart = startIdx + TOOL_CALL_START.length;
      const endIdx = text.indexOf(TOOL_CALL_END, bodyStart);
      if (endIdx === -1) return false;
      count += 1;
      cursor = endIdx + TOOL_CALL_END.length;
    }
    return count > 0 && parseToolCallsFromText(text).length > 0;
  }

  function findComposerElement() {
    const { siteId } = currentSite();
    if (siteId === "deepseek") {
      return (
        document.querySelector("textarea#chat-input") ||
        document.querySelector("textarea[placeholder]") ||
        document.querySelector("div[contenteditable='true'][role='textbox']") ||
        document.querySelector("textarea")
      );
    }
    if (siteId === "chatgpt") {
      return (
        document.querySelector("#prompt-textarea[contenteditable='true']") ||
        document.querySelector("textarea#prompt-textarea") ||
        document.querySelector("div[contenteditable='true'][role='textbox']") ||
        document.querySelector("textarea")
      );
    }
    if (siteId === "gemini") {
      return (
        document.querySelector("rich-textarea .ql-editor[contenteditable='true']") ||
        document.querySelector(".ql-editor[contenteditable='true']") ||
        document.querySelector("[contenteditable='true'][role='textbox']") ||
        document.querySelector("textarea")
      );
    }
    return (
      document.querySelector("textarea") ||
      document.querySelector("[contenteditable='true'][role='textbox']")
    );
  }

  function readComposerText(el) {
    if (!el) return "";
    if (el.tagName === "TEXTAREA" || el.tagName === "INPUT") {
      return el.value || "";
    }
    return el.innerText || el.textContent || "";
  }

  function setNativeTextareaValue(textarea, value) {
    const proto = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value");
    if (proto && typeof proto.set === "function") {
      proto.set.call(textarea, value);
    } else {
      textarea.value = value;
    }
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
    textarea.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function fillComposer(text, append = true) {
    const el = findComposerElement();
    if (!el) {
      return { ok: false, reason: "未找到当前页面的输入框，请使用「复制」后手动粘贴" };
    }
    el.focus();

    if (el.tagName === "TEXTAREA" || el.tagName === "INPUT") {
      const existing = el.value || "";
      const nextValue =
        append && existing.trim() ? `${existing.replace(/\s+$/, "")}\n\n${text}` : text;
      setNativeTextareaValue(el, nextValue);
      return { ok: true, element: el };
    }

    if (el.isContentEditable) {
      const existing = (el.innerText || "").trim();
      const nextValue = append && existing ? `${existing}\n\n${text}` : text;
      try {
        const selection = window.getSelection();
        const range = document.createRange();
        range.selectNodeContents(el);
        if (!append || !existing) {
          selection?.removeAllRanges();
          selection?.addRange(range);
        } else {
          range.collapse(false);
          selection?.removeAllRanges();
          selection?.addRange(range);
          document.execCommand("insertText", false, "\n\n");
        }
        const inserted = document.execCommand(
          "insertText",
          false,
          append && existing ? text : nextValue,
        );
        if (!inserted) {
          el.textContent = nextValue;
        }
      } catch {
        el.textContent = nextValue;
      }
      el.dispatchEvent(
        new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }),
      );
      return { ok: true, element: el };
    }

    return { ok: false, reason: "当前输入框不支持自动填入，请使用「复制」" };
  }

  function isButtonEnabled(btn) {
    if (!btn) return false;
    if (btn.disabled) return false;
    if (btn.getAttribute("aria-disabled") === "true") return false;
    const cls = String(btn.className || "");
    if (cls.includes("disabled")) return false;
    const style = window.getComputedStyle(btn);
    return style.display !== "none" && style.visibility !== "hidden";
  }

  function findSendButton(composer) {
    const explicitSelectors = [
      "button[data-testid='send-button']",
      "button[data-testid='composer-send-button']",
      "button.send-button",
      "button[aria-label*='Send' i]",
      "button[aria-label*='发送']",
      "[role='button'][aria-label*='Send' i]",
      "[role='button'][aria-label*='发送']",
    ];
    for (const sel of explicitSelectors) {
      const btn = document.querySelector(sel);
      if (btn && isButtonEnabled(btn)) return btn;
    }

    // DeepSeek / custom SPA fallback: walk up near composer to find trailing icon button
    let container = composer?.parentElement;
    for (let depth = 0; container && depth < 6; depth += 1) {
      const candidates = Array.from(container.querySelectorAll("button, [role='button']")).filter(
        (el) => {
          if (!el.querySelector("svg") && !String(el.textContent || "").trim()) return false;
          const label = `${el.getAttribute("aria-label") || ""} ${el.textContent || ""}`.toLowerCase();
          if (
            /(deepthink|深度思考|search|联网|attach|upload|附件|语音|voice|stop|停止)/.test(label)
          ) {
            return false;
          }
          return true;
        },
      );
      const enabled = candidates.filter(isButtonEnabled);
      if (enabled.length > 0) {
        return enabled[enabled.length - 1];
      }
      container = container.parentElement;
    }
    return null;
  }

  function isSiteGenerating() {
    const stopSelectors = [
      "button[data-testid='stop-button']",
      "button[aria-label*='Stop' i]",
      "button[aria-label*='停止']",
      "[role='button'][aria-label*='Stop' i]",
      "[role='button'][aria-label*='停止']",
    ];
    return stopSelectors.some((sel) => {
      const el = document.querySelector(sel);
      if (!el) return false;
      const style = window.getComputedStyle(el);
      return style.display !== "none" && style.visibility !== "hidden";
    });
  }

  function dispatchEnterKey(composer) {
    if (!composer) return;
    composer.focus();
    const opts = {
      key: "Enter",
      code: "Enter",
      keyCode: 13,
      which: 13,
      bubbles: true,
      cancelable: true,
    };
    composer.dispatchEvent(new KeyboardEvent("keydown", opts));
    composer.dispatchEvent(new KeyboardEvent("keypress", opts));
    composer.dispatchEvent(new KeyboardEvent("keyup", opts));
  }

  async function triggerNativeSend(composer) {
    if (!composer) return false;
    isDispatchingProgrammaticSend = true;
    try {
      const sendBtn = findSendButton(composer);
      if (sendBtn && isButtonEnabled(sendBtn)) {
        sendBtn.click();
      } else {
        dispatchEnterKey(composer);
      }

      await new Promise((r) => setTimeout(r, 240));
      if (!readComposerText(composer).trim()) {
        return true;
      }

      // Single alternate fallback (if click didn't submit try Enter, or vice versa)
      if (sendBtn) {
        dispatchEnterKey(composer);
      } else {
        const retryBtn = findSendButton(composer);
        if (retryBtn && isButtonEnabled(retryBtn)) {
          retryBtn.click();
        }
      }
      await new Promise((r) => setTimeout(r, 220));
      return !readComposerText(composer).trim();
    } finally {
      isDispatchingProgrammaticSend = false;
    }
  }

  function conversationHasPreamble() {
    const key = window.location.pathname;
    if (key !== "/" && key !== "/app" && injectedPaths.has(key)) {
      return true;
    }
    const container = document.querySelector("main") || document.body;
    const text = container?.innerText || "";
    if (text.includes(CAPABILITY_PREAMBLE_MARKER)) {
      return true;
    }
    return assistantMessageNodes().length > 0 && injectedPaths.has(key);
  }

  function markConversationInjected() {
    injectedPaths.add(window.location.pathname);
  }

  function maybeInterceptFirstTurnSend(event, composer) {
    if (isDispatchingProgrammaticSend) return false;
    consecutiveAutoTurns = 0;

    if (!pageContext.connected || !pageContext.prefs?.autoInjectOnFirstTurn || !pageContext.preamble) {
      return false;
    }
    if (conversationHasPreamble()) {
      return false;
    }

    const userText = readComposerText(composer).trim();
    if (!userText) return false;
    if (userText.includes(CAPABILITY_PREAMBLE_MARKER) || userText.includes(TOOL_RESULT_START)) {
      markConversationInjected();
      return false;
    }

    event.preventDefault();
    event.stopImmediatePropagation();

    const combined = `${pageContext.preamble}\n\n${userText}`;
    fillComposer(combined, false);
    markConversationInjected();

    window.requestAnimationFrame(() => {
      setTimeout(() => {
        void triggerNativeSend(composer);
      }, 60);
    });
    return true;
  }

  // Capture user Enter press on composer
  document.addEventListener(
    "keydown",
    (e) => {
      if (isDispatchingProgrammaticSend) return;
      if (e.key !== "Enter" || e.shiftKey || e.ctrlKey || e.metaKey || e.altKey || e.isComposing) {
        return;
      }
      const composer = findComposerElement();
      if (!composer) return;
      if (e.target !== composer && !composer.contains(e.target)) return;
      maybeInterceptFirstTurnSend(e, composer);
    },
    true,
  );

  // Capture user click on Send button
  document.addEventListener(
    "click",
    (e) => {
      if (isDispatchingProgrammaticSend) return;
      const composer = findComposerElement();
      if (!composer) return;
      const btn = findSendButton(composer);
      if (!btn || (e.target !== btn && !btn.contains(e.target))) return;
      maybeInterceptFirstTurnSend(e, composer);
    },
    true,
  );

  function evaluateLatestTurn() {
    const turn = extractLatestAssistantTurn();
    const { text, nodeCount } = turn;

    if (!text.includes(TOOL_CALL_START)) {
      lastTurnSignature = "";
      return;
    }
    if (isSiteGenerating()) {
      // Wait for stream completion
      scheduleTurnCheck(1100);
      return;
    }
    if (!hasCompletedToolCalls(text)) {
      return;
    }

    const calls = parseToolCallsFromText(text);
    if (calls.length === 0) return;

    const { siteId, siteDomain } = currentSite();
    const turnKey = `${window.location.pathname}::${nodeCount}::${calls
      .map((c) => `${c.id}:${c.name}:${JSON.stringify(c.arguments)}`)
      .join("|")}`;

    if (processedTurnKeys.has(turnKey)) {
      return;
    }
    processedTurnKeys.add(turnKey);

    chrome.runtime
      .sendMessage({
        type: "QIOQIO_PAGE_TURN_CALLS",
        turnKey,
        calls,
        siteId,
        siteDomain,
      })
      .catch(() => {});
  }

  function scheduleTurnCheck(delayMs = 950) {
    const turn = extractLatestAssistantTurn();
    const sig = `${turn.nodeCount}:${turn.text.length}:${turn.text.slice(-40)}`;
    if (sig !== lastTurnSignature) {
      lastTurnSignature = sig;
      if (settleTimer) {
        clearTimeout(settleTimer);
        settleTimer = null;
      }
    }
    if (settleTimer) {
      clearTimeout(settleTimer);
    }
    settleTimer = window.setTimeout(() => {
      settleTimer = null;
      evaluateLatestTurn();
    }, delayMs);
  }

  const observer = new MutationObserver((mutations) => {
    const hudHost = document.getElementById("qioqio-page-hud");
    if (
      hudHost &&
      mutations.every((m) => m.target === hudHost || hudHost.contains(m.target))
    ) {
      return;
    }
    scheduleTurnCheck(950);
  });

  if (document.body) {
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
    });
  } else {
    document.addEventListener("DOMContentLoaded", () => {
      if (document.body) {
        observer.observe(document.body, {
          childList: true,
          subtree: true,
          characterData: true,
        });
      }
    });
  }

  async function waitUntilGenerationStops(maxWaitMs = 4000) {
    const deadline = Date.now() + maxWaitMs;
    while (isSiteGenerating() && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 250));
    }
  }

  async function handleDeliverResults(msg) {
    const text = String(msg?.text || "");
    if (!text) return;
    await waitUntilGenerationStops(4000);

    const composer = findComposerElement();
    const existing = readComposerText(composer).trim();
    const canAutoSend =
      Boolean(msg?.autoSend) &&
      Boolean(composer) &&
      !existing &&
      consecutiveAutoTurns < MAX_CONSECUTIVE_AUTO_TURNS;

    if (canAutoSend) {
      const filled = fillComposer(text, false);
      if (filled.ok) {
        consecutiveAutoTurns += 1;
        hudState.pendingDeliveryText = "";
        hudState.status = "idle";
        hudState.message = "已自动发回工具结果";
        renderHud();
        window.requestAnimationFrame(() => {
          setTimeout(async () => {
            const sent = await triggerNativeSend(filled.element || composer);
            if (!sent) {
              hudState.status = "approval";
              hudState.message = "结果已填入输入框，请按回车发送";
              renderHud();
            } else {
              setTimeout(() => {
                if (hudState.message === "已自动发回工具结果") {
                  hudState.message = "";
                  renderHud();
                }
              }, 2200);
            }
          }, 60);
        });
        return;
      }
    }

    hudState.pendingDeliveryText = text;
    hudState.status = "approval";
    hudState.message =
      consecutiveAutoTurns >= MAX_CONSECUTIVE_AUTO_TURNS
        ? "已达连续自动执行上限，请手动发送"
        : existing
          ? "输入框已有草稿，点击下方按钮发送结果"
          : "工具执行完成，请确认发送结果";
    renderHud();
  }

  // ---------- Shadow DOM HUD ----------
  let hudHost = null;
  let hudRoot = null;

  function ensureHud() {
    const mountTarget = document.documentElement || document.body;
    if (!mountTarget) return null;

    if (hudHost && hudRoot) {
      if (!hudHost.isConnected) {
        mountTarget.appendChild(hudHost);
      }
      return hudRoot;
    }

    const host = document.createElement("div");
    host.id = "qioqio-page-hud";
    host.style.cssText =
      "position:fixed;right:16px;bottom:16px;z-index:2147483000;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC',sans-serif;";
    const shadow = host.attachShadow({ mode: "open" });

    const style = document.createElement("style");
    style.textContent = `
      :host {
        --bg: #fdfbf7;
        --sunken: #efe8df;
        --fg: #2e221d;
        --fg2: #6b574c;
        --line: rgba(120,90,78,0.2);
        --primary: #3e2d25;
        --primary-fg: #fffcf8;
        --warn: #b4690e;
        --ok: #1f7a4c;
        --err: #b8382c;
      }
      @media (prefers-color-scheme: dark) {
        :host {
          --bg: #212023;
          --sunken: #2a282c;
          --fg: #f3f1ee;
          --fg2: #b8b1a9;
          --line: rgba(255,255,255,0.14);
          --primary: #e7ddd3;
          --primary-fg: #1d1815;
          --warn: #e5a94c;
          --ok: #58c98a;
          --err: #ee7468;
        }
      }
      .wrap { display:flex; flex-direction:column; align-items:flex-end; gap:8px; color:var(--fg); font-size:12px; }
      .panel {
        width: 316px;
        max-height: 70vh;
        overflow-y: auto;
        background: var(--bg);
        border: 1px solid var(--line);
        border-radius: 16px;
        box-shadow: 0 12px 32px rgba(0,0,0,0.18);
        padding: 12px;
        display: flex;
        flex-direction: column;
        gap: 8px;
      }
      .pill-btn {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        padding: 5px 11px 5px 7px;
        border-radius: 999px;
        border: 1px solid var(--line);
        background: var(--bg);
        color: var(--fg);
        font-size: 11.5px;
        font-weight: 500;
        cursor: pointer;
        box-shadow: 0 6px 18px rgba(0,0,0,0.14);
        transition: transform 0.14s ease, box-shadow 0.14s ease;
      }
      .pill-btn:hover {
        transform: translateY(-1px);
        box-shadow: 0 8px 22px rgba(0,0,0,0.18);
      }
      .pill-icon {
        width: 18px;
        height: 18px;
        object-fit: contain;
        flex-shrink: 0;
      }
      .dot { width:7px; height:7px; border-radius:999px; background:var(--fg2); }
      .dot.ok { background:var(--ok); }
      .dot.warn { background:var(--warn); }
      .dot.err { background:var(--err); }
      .hdr { display:flex; align-items:center; justify-content:space-between; font-weight:600; font-size:12.5px; }
      .card { background:var(--sunken); border-radius:8px; padding:8px; display:flex; flex-direction:column; gap:6px; }
      .card-title { font-weight:600; font-size:12px; word-break:break-word; }
      .hint { font-size:11px; color:var(--fg2); }
      .pre {
        margin:0; padding:6px; border-radius:6px; background:var(--bg); border:1px solid var(--line);
        font-family:ui-monospace,Menlo,monospace; font-size:10.5px; white-space:pre-wrap; word-break:break-word;
        max-height:160px; overflow-y:auto;
      }
      .row { display:flex; flex-wrap:wrap; gap:6px; align-items:center; }
      .btn {
        border:1px solid var(--line); border-radius:6px; padding:4px 9px; font-size:11px;
        font-weight:500; background:var(--bg); color:var(--fg); cursor:pointer;
      }
      .btn-primary { background:var(--primary); color:var(--primary-fg); border-color:transparent; }
      label.chk { display:flex; align-items:center; gap:6px; font-size:11.5px; cursor:pointer; }
    `;
    const container = document.createElement("div");
    container.className = "wrap";
    shadow.append(style, container);
    mountTarget.appendChild(host);
    hudHost = host;
    hudRoot = container;
    return hudRoot;
  }

  function updatePref(patch) {
    chrome.runtime
      .sendMessage({ type: "QIOQIO_UPDATE_PREFS", prefs: patch })
      .then((res) => {
        if (res?.prefs) {
          pageContext.prefs = res.prefs;
          renderHud();
        }
      })
      .catch(() => {});
  }

  function renderHud() {
    const container = ensureHud();
    if (!container) return;
    container.replaceChildren();

    const approvals = hudState.pendingApprovals.length
      ? hudState.pendingApprovals
      : pageContext.pendingApprovals || [];
    const hasActionable =
      approvals.length > 0 ||
      Boolean(hudState.pendingManualTurn) ||
      Boolean(hudState.pendingDeliveryText) ||
      hudState.status === "running" ||
      hudState.status === "error";

    if (hudState.expanded || hasActionable) {
      const panel = document.createElement("div");
      panel.className = "panel";

      const hdr = document.createElement("div");
      hdr.className = "hdr";
      const title = document.createElement("span");
      title.textContent = pageContext.connected
        ? `QioQio · 已选 ${pageContext.selectedToolsCount + pageContext.selectedSkillsCount} 项能力`
        : "QioQio · 未登录桌面端";
      const closeBtn = document.createElement("button");
      closeBtn.className = "btn";
      closeBtn.textContent = "收起";
      closeBtn.addEventListener("click", () => {
        hudState.expanded = false;
        if (!approvals.length && hudState.status !== "running") {
          hudState.message = "";
        }
        renderHud();
      });
      hdr.append(title, closeBtn);
      panel.appendChild(hdr);

      if (hudState.message) {
        const msgEl = document.createElement("div");
        msgEl.className = "hint";
        msgEl.textContent = hudState.message;
        panel.appendChild(msgEl);
      }

      for (const ap of approvals) {
        const card = document.createElement("div");
        card.className = "card";
        const ct = document.createElement("div");
        ct.className = "card-title";
        ct.textContent = `待你确认：${ap.capabilityName || ap.capabilityId}`;
        card.appendChild(ct);
        if (ap.sideEffectsHint) {
          const hint = document.createElement("div");
          hint.className = "hint";
          hint.textContent = ap.sideEffectsHint;
          card.appendChild(hint);
        }
        if (ap.argumentsSummary) {
          const pre = document.createElement("pre");
          pre.className = "pre";
          pre.textContent = ap.argumentsSummary;
          card.appendChild(pre);
        }
        const actions = document.createElement("div");
        actions.className = "row";
        for (const [decision, label, cls] of [
          ["allow_once", "允许本次", "btn btn-primary"],
          ["allow_persist", "始终允许", "btn"],
          ["deny_once", "拒绝", "btn"],
        ]) {
          const b = document.createElement("button");
          b.className = cls;
          b.textContent = label;
          b.addEventListener("click", () => {
            chrome.runtime
              .sendMessage({
                type: "QIOQIO_DECIDE_APPROVAL",
                approvalId: ap.approvalId,
                decision,
              })
              .then((res) => {
                if (res?.pendingApprovals) {
                  hudState.pendingApprovals = res.pendingApprovals;
                }
                renderHud();
              })
              .catch(() => {});
          });
          actions.appendChild(b);
        }
        card.appendChild(actions);
        panel.appendChild(card);
      }

      if (hudState.pendingManualTurn) {
        const turn = hudState.pendingManualTurn;
        const card = document.createElement("div");
        card.className = "card";
        const ct = document.createElement("div");
        ct.className = "card-title";
        ct.textContent = `检测到 ${turn.calls.length} 个工具调用`;
        const runBtn = document.createElement("button");
        runBtn.className = "btn btn-primary";
        runBtn.textContent = "立即执行并回传";
        runBtn.addEventListener("click", () => {
          hudState.pendingManualTurn = null;
          hudState.status = "running";
          renderHud();
          chrome.runtime
            .sendMessage({
              type: "QIOQIO_EXECUTE_TURN_CALLS",
              turnKey: turn.turnKey,
              calls: turn.calls,
              siteDomain: turn.siteDomain,
              manual: true,
            })
            .catch(() => {});
        });
        card.append(ct, runBtn);
        panel.appendChild(card);
      }

      if (hudState.pendingDeliveryText) {
        const card = document.createElement("div");
        card.className = "card";
        const row = document.createElement("div");
        row.className = "row";
        const sendNowBtn = document.createElement("button");
        sendNowBtn.className = "btn btn-primary";
        sendNowBtn.textContent = "填入并发送结果";
        sendNowBtn.addEventListener("click", async () => {
          const txt = hudState.pendingDeliveryText;
          const res = fillComposer(txt, true);
          if (res.ok) {
            hudState.pendingDeliveryText = "";
            hudState.status = "idle";
            hudState.message = "";
            renderHud();
            await triggerNativeSend(res.element || findComposerElement());
          }
        });
        const copyBtn = document.createElement("button");
        copyBtn.className = "btn";
        copyBtn.textContent = "复制";
        copyBtn.addEventListener("click", () => {
          void navigator.clipboard.writeText(hudState.pendingDeliveryText);
        });
        row.append(sendNowBtn, copyBtn);
        card.appendChild(row);
        panel.appendChild(card);
      }

      if (hudState.expanded) {
        for (const [key, label] of [
          ["autoInjectOnFirstTurn", "首轮发送自动附带能力"],
          ["autoExecuteCalls", "自动执行已放行调用"],
          ["autoSendResults", "执行后自动填入并发送"],
        ]) {
          const lbl = document.createElement("label");
          lbl.className = "chk";
          const cb = document.createElement("input");
          cb.type = "checkbox";
          cb.checked = Boolean(pageContext.prefs?.[key]);
          cb.addEventListener("change", () => updatePref({ [key]: cb.checked }));
          const sp = document.createElement("span");
          sp.textContent = label;
          lbl.append(cb, sp);
          panel.appendChild(lbl);
        }

        const quickRow = document.createElement("div");
        quickRow.className = "row";
        const injectNow = document.createElement("button");
        injectNow.className = "btn";
        injectNow.textContent = "立即填入能力声明";
        injectNow.disabled = !pageContext.preamble;
        injectNow.addEventListener("click", () => {
          if (pageContext.preamble) {
            fillComposer(pageContext.preamble, true);
            markConversationInjected();
            hudState.expanded = false;
            renderHud();
          }
        });
        const refreshCtx = document.createElement("button");
        refreshCtx.className = "btn";
        refreshCtx.textContent = "刷新同步";
        refreshCtx.addEventListener("click", () => void refreshPageContext(true));
        quickRow.append(injectNow, refreshCtx);
        panel.appendChild(quickRow);
      }

      container.appendChild(panel);
    }

    const pill = document.createElement("button");
    pill.className = "pill-btn";
    const iconUrl = chrome.runtime?.getURL ? chrome.runtime.getURL("icons/icon-48.png") : "";
    if (iconUrl) {
      const img = document.createElement("img");
      img.src = iconUrl;
      img.alt = "QioQio";
      img.className = "pill-icon";
      pill.appendChild(img);
    }
    const dot = document.createElement("span");
    const total = pageContext.selectedToolsCount + pageContext.selectedSkillsCount;
    dot.className = `dot ${
      !pageContext.connected
        ? "err"
        : approvals.length > 0 || hudState.status === "running"
          ? "warn"
          : "ok"
    }`;
    const txt = document.createElement("span");
    txt.textContent = !pageContext.connected
      ? "未连接"
      : approvals.length > 0
        ? `待审批 (${approvals.length})`
        : hudState.status === "running"
          ? "执行中…"
          : `已就绪 (${total})`;
    pill.append(dot, txt);
    pill.addEventListener("click", () => {
      hudState.expanded = !hudState.expanded;
      renderHud();
    });
    container.appendChild(pill);
  }

  const retryDelaysMs = [600, 1400, 2600];

  async function refreshPageContext(force = false, attempt = 0) {
    try {
      const site = currentSite();
      const ctx = await chrome.runtime.sendMessage({
        type: "QIOQIO_GET_PAGE_CONTEXT",
        force,
        siteLabel: site.label,
      });
      if (ctx && typeof ctx === "object") {
        pageContext = ctx;
        if (Array.isArray(ctx.pendingApprovals)) {
          hudState.pendingApprovals = ctx.pendingApprovals;
        }
        renderHud();
        return;
      }
      throw new Error("empty_context");
    } catch {
      renderHud();
      if (attempt < retryDelaysMs.length) {
        setTimeout(() => {
          void refreshPageContext(force, attempt + 1);
        }, retryDelaysMs[attempt]);
      }
    }
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message !== "object") return false;

    if (message.type === "QIOQIO_PING") {
      sendResponse({ ok: true, id: CONTENT_INSTANCE_ID });
      return false;
    }

    if (message.type === "QIOQIO_SCAN_PAGE") {
      sendResponse({
        ok: true,
        siteId: currentSite().siteId,
        host: HOST,
        text: extractRecentAssistantText(),
      });
      return false;
    }

    if (message.type === "QIOQIO_FILL_COMPOSER") {
      const res = fillComposer(String(message.text || ""), message.append !== false);
      if (res.ok && String(message.text || "").includes(CAPABILITY_PREAMBLE_MARKER)) {
        markConversationInjected();
      }
      if (res.ok && message.autoSend) {
        const target = res.element || findComposerElement();
        window.requestAnimationFrame(() => {
          setTimeout(() => {
            void triggerNativeSend(target);
          }, 60);
        });
      }
      sendResponse({ ok: res.ok, reason: res.reason });
      return false;
    }

    if (message.type === "QIOQIO_CONTEXT_UPDATED" && message.context) {
      pageContext = message.context;
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_HUD_STATE") {
      if (message.status) hudState.status = message.status;
      if (message.message !== undefined) hudState.message = message.message;
      if (message.runningTool !== undefined) hudState.runningTool = message.runningTool;
      if (Array.isArray(message.pendingApprovals)) {
        hudState.pendingApprovals = message.pendingApprovals;
      }
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_HUD_PENDING_CALLS") {
      hudState.pendingManualTurn = {
        turnKey: message.turnKey,
        calls: message.calls || [],
        siteDomain: message.siteDomain || currentSite().siteDomain,
      };
      hudState.status = "approval";
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_DELIVER_TOOL_RESULTS") {
      void handleDeliverResults(message);
      return false;
    }

    return false;
  });

  function bootHud() {
    ensureHud();
    renderHud();
    void refreshPageContext(false, 0);
  }

  window.addEventListener("qioqio-refresh-context", () => {
    ensureHud();
    renderHud();
    void refreshPageContext(false, 0);
  });

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bootHud);
  } else {
    bootHud();
  }
})();

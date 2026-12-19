/**
 * QioQio 网页协作扩展 Content Script：
 * - 首轮发送前在用户主动按下 Enter/点击发送时自动附带能力声明（不劫持页面 fetch/XHR，走浏览器原生发包与原生 PoW）；
 * - 监听最新助手消息，待流式输出彻底结束且 `<<<QIOQIO_TOOL_CALL>>>` 块完整闭合后，自动委托后台调用本地工具；
 * - 对接策略/审批门禁：无需审批的工具自动执行后原生回填并发送（限连续最多 8 轮）；需审批操作在右下角轻量浮窗一键确认；
 * - Shadow DOM 隔离的轻量 HUD，不干扰原站排版。
 */
(() => {
  const INSTANCE_TOKEN = `qio-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  const ROOT_INSTANCE_ATTR = "qioqioInstance";

  if (document.documentElement) {
    document.documentElement.dataset[ROOT_INSTANCE_ATTR] = INSTANCE_TOKEN;
  }
  window.dispatchEvent(
    new CustomEvent("qioqio-instance-replaced", { detail: { token: INSTANCE_TOKEN } }),
  );
  document.querySelectorAll("#qioqio-page-hud").forEach((node) => node.remove());

  const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
  const TOOL_CALL_END = "<<<END_QIOQIO_TOOL_CALL>>>";
  const TOOL_RESULT_START = "<<<QIOQIO_TOOL_RESULT>>>";
  const PROTOCOL_VERSION = "qioqio.tool.v1";
  const CAPABILITY_PREAMBLE_MARKER = "[QioQio Dynamic Capabilities";
  const CONV_DECISIONS_KEY = "qioqio_conv_decisions_v1";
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
    compactPreamble: "",
    maxInputChars: 30_000,
    activeWorkspace: "",
    workspaceRoots: [],
    pendingApprovals: [],
  };

  let hudState = {
    expanded: false,
    activationDismissed: false,
    status: "idle", // idle | running | approval | error
    message: "",
    runningTool: "",
    steps: [],
    pendingApprovals: [],
    pendingManualTurn: null, // { turnKey, calls, siteDomain }
    pendingWorkspaceTurn: null, // { turnKey, calls, siteId, siteDomain, failedTool }
    pickingWorkspace: false,
    pendingDeliveryText: "",
    pendingComposerSend: false,
    promptHighlight: false,
    loginPending: false,
    copiedNotice: false,
  };

  let tornDown = false;
  let routeTimerId = null;
  let lastSurfaceMode = "none"; // "none" | "panel" | "bubble"
  const pendingDecisionIds = new Set();

  let isDispatchingProgrammaticSend = false;
  let stoppedUntilNextUserMessage = false;
  let consecutiveAutoTurns = 0;
  let lastTurnSignature = "";
  let settleTimer = null;
  let approvalTickerId = null;
  let knownApprovalIds = new Set();
  let lastKnownPath = window.location.pathname || "/";
  let lastDecisionEvent = null; // { path, decision, at }
  const injectedPaths = new Set();
  const processedTurnKeys = new Set();

  function isExtensionContextAlive() {
    return Boolean(typeof chrome !== "undefined" && chrome.runtime && chrome.runtime.id);
  }

  function isActiveInstance() {
    return (
      !tornDown &&
      isExtensionContextAlive() &&
      (!document.documentElement ||
        document.documentElement.dataset[ROOT_INSTANCE_ATTR] === INSTANCE_TOKEN)
    );
  }

  function loadConversationDecisions() {
    try {
      const raw = window.sessionStorage?.getItem(CONV_DECISIONS_KEY);
      const parsed = raw ? JSON.parse(raw) : {};
      return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
    } catch {
      return {};
    }
  }

  function saveConversationDecisions(map) {
    try {
      const entries = Object.entries(map).slice(-60);
      window.sessionStorage?.setItem(CONV_DECISIONS_KEY, JSON.stringify(Object.fromEntries(entries)));
    } catch {
      // Ignore storage quota errors
    }
  }

  function currentConversationKey() {
    return `${HOST}:${window.location.pathname || "/"}`;
  }

  function isRootPath(pathname) {
    const clean = (pathname || "/").replace(/\/+$/, "") || "/";
    return clean === "/" || clean === "/app" || clean === "/new" || clean === "/chat";
  }

  function getConversationDecision(pathname = window.location.pathname) {
    const key = `${HOST}:${pathname || "/"}`;
    const map = loadConversationDecisions();
    const val = map[key];
    return val === "enabled" || val === "disabled" ? val : "undecided";
  }

  function setConversationDecision(decision, pathname = window.location.pathname) {
    const key = `${HOST}:${pathname || "/"}`;
    const map = loadConversationDecisions();
    if (decision === "undecided") {
      delete map[key];
    } else {
      map[key] = decision;
      lastDecisionEvent = { path: pathname || "/", decision, at: Date.now() };
    }
    saveConversationDecisions(map);
  }

  function syncConversationRoute() {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    const curPath = window.location.pathname || "/";
    if (curPath === lastKnownPath) return;
    const prevPath = lastKnownPath;
    lastKnownPath = curPath;

    const map = loadConversationDecisions();
    const prevWasRoot = isRootPath(prevPath);
    const curIsRoot = isRootPath(curPath);

    if (
      prevWasRoot &&
      !curIsRoot &&
      lastDecisionEvent &&
      lastDecisionEvent.path === prevPath &&
      Date.now() - lastDecisionEvent.at < 15_000
    ) {
      map[`${HOST}:${curPath}`] = lastDecisionEvent.decision;
      delete map[`${HOST}:${prevPath}`];
      saveConversationDecisions(map);
      if (injectedPaths.has(prevPath)) {
        injectedPaths.add(curPath);
        injectedPaths.delete(prevPath);
      }
      renderHud();
      return;
    }

    if (!prevWasRoot && curIsRoot) {
      delete map[`${HOST}:${curPath}`];
      saveConversationDecisions(map);
    }

    consecutiveAutoTurns = 0;
    stoppedUntilNextUserMessage = false;
    pendingDecisionIds.clear();
    hudState.expanded = false;
    hudState.activationDismissed = false;
    hudState.pendingComposerSend = false;
    hudState.promptHighlight = false;
    hudState.pendingManualTurn = null;
    hudState.pendingWorkspaceTurn = null;
    hudState.pickingWorkspace = false;
    hudState.pendingDeliveryText = "";
    hudState.steps = [];
    hudState.message = "";
    hudState.status = "idle";
    renderHud();
  }

  function currentSite() {
    if (HOST === "chat.deepseek.com" || HOST.endsWith(".deepseek.com")) {
      return { siteId: "deepseek", siteDomain: "chat.deepseek.com", label: "DeepSeek" };
    }
    if (HOST === "chatgpt.com" || HOST === "chat.openai.com" || HOST.endsWith(".chatgpt.com")) {
      return { siteId: "chatgpt", siteDomain: "chatgpt.com", label: "ChatGPT" };
    }
    if (HOST === "claude.ai" || HOST.endsWith(".claude.ai")) {
      return { siteId: "claude", siteDomain: "claude.ai", label: "Claude" };
    }
    if (HOST === "gemini.google.com") {
      return { siteId: "gemini", siteDomain: "gemini.google.com", label: "Gemini" };
    }
    if (HOST === "www.doubao.com" || HOST === "doubao.com" || HOST.endsWith(".doubao.com")) {
      return { siteId: "doubao", siteDomain: "www.doubao.com", label: "豆包" };
    }
    if (HOST === "kimi.moonshot.cn" || HOST === "www.kimi.com" || HOST === "kimi.com" || HOST.endsWith(".kimi.com")) {
      return { siteId: "kimi", siteDomain: "kimi.moonshot.cn", label: "Kimi" };
    }
    if (HOST === "chat.qwen.ai" || HOST === "tongyi.aliyun.com") {
      return { siteId: "qwen", siteDomain: "chat.qwen.ai", label: "通义千问" };
    }
    if (HOST === "yuanbao.tencent.com" || HOST.endsWith(".yuanbao.tencent.com")) {
      return { siteId: "yuanbao", siteDomain: "yuanbao.tencent.com", label: "腾讯元宝" };
    }
    if (HOST === "www.perplexity.ai" || HOST === "perplexity.ai" || HOST.endsWith(".perplexity.ai")) {
      return { siteId: "perplexity", siteDomain: "www.perplexity.ai", label: "Perplexity" };
    }
    if (HOST === "grok.com" || HOST.endsWith(".grok.com")) {
      return { siteId: "grok", siteDomain: "grok.com", label: "Grok" };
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
    if (siteId === "claude") {
      return Array.from(
        document.querySelectorAll(
          "[data-testid='assistant-message'], .font-claude-message, [data-is-streaming]",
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
    return Array.from(
      document.querySelectorAll(
        "[data-message-author-role='assistant'], [class*='markdown'], article",
      ),
    );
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
    if (siteId === "claude") {
      return (
        document.querySelector("div.ProseMirror[contenteditable='true']") ||
        document.querySelector("[contenteditable='true'][role='textbox']") ||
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
      document.querySelector("[contenteditable='true'][role='textbox']") ||
      document.querySelector("[contenteditable='true']")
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

  function findStopButton() {
    const stopSelectors = [
      "button[data-testid='stop-button']",
      "button[aria-label*='Stop' i]",
      "button[aria-label*='停止']",
      "[role='button'][aria-label*='Stop' i]",
      "[role='button'][aria-label*='停止']",
      "button[title*='Stop' i]",
      "button[title*='停止']",
    ];
    for (const sel of stopSelectors) {
      const el = document.querySelector(sel);
      if (!el) continue;
      const style = window.getComputedStyle(el);
      if (style.display !== "none" && style.visibility !== "hidden") {
        return el;
      }
    }
    return null;
  }

  function isSiteGenerating() {
    return Boolean(findStopButton());
  }

  function clickSiteStopButton() {
    const btn = findStopButton();
    if (btn && typeof btn.click === "function") {
      btn.click();
      return true;
    }
    return false;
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

  async function enableConversation({ sendPending = false } = {}) {
    if (!isActiveInstance()) return;
    setConversationDecision("enabled");
    hudState.promptHighlight = false;
    hudState.activationDismissed = false;
    const site = currentSite();
    chrome.runtime
      .sendMessage({
        type: "QIOQIO_ENSURE_WEB_AGENT",
        siteId: site.siteId,
        siteDomain: site.siteDomain,
        url: window.location.href,
      })
      .catch(() => {});

    const wasPending = hudState.pendingComposerSend || sendPending;
    hudState.pendingComposerSend = false;
    renderHud();

    if (wasPending) {
      const composer = findComposerElement();
      const userText = readComposerText(composer).trim();
      if (composer && userText) {
        stoppedUntilNextUserMessage = false;
        hudState.steps = [];
        if (
          pageContext.connected &&
          pageContext.preamble &&
          !conversationHasPreamble() &&
          !userText.includes(CAPABILITY_PREAMBLE_MARKER)
        ) {
          const picked = pickFirstTurnPreamble(userText);
          if (picked.preamble) {
            fillComposer(`${picked.preamble}\n\n${userText}`, false);
            markConversationInjected();
          } else {
            showTransientMessage(
              picked.mode === "user_over_limit"
                ? "内容超过站点单次字数上限，建议分段发送"
                : "输入较长，本轮未附带能力声明",
            );
          }
        }
        window.requestAnimationFrame(() => {
          setTimeout(() => {
            void triggerNativeSend(composer);
          }, 60);
        });
      }
    }
  }

  function showTransientMessage(msg, ms = 3500) {
    hudState.message = msg;
    renderHud();
    setTimeout(() => {
      if (!isActiveInstance()) return;
      if (hudState.message === msg) {
        hudState.message = "";
        renderHud();
      }
    }, ms);
  }

  function pickFirstTurnPreamble(userText) {
    const limit = Number(pageContext.maxInputChars) || 30_000;
    const full = pageContext.preamble || "";
    const compact = pageContext.compactPreamble || "";
    if (full && full.length + 2 + userText.length <= limit) {
      return { preamble: full, mode: "full" };
    }
    if (compact && compact.length + 2 + userText.length <= limit) {
      return { preamble: compact, mode: "compact" };
    }
    return {
      preamble: "",
      mode: userText.length > limit ? "user_over_limit" : "skipped",
    };
  }

  function disableConversation({ sendPending = false } = {}) {
    if (!isActiveInstance()) return;
    setConversationDecision("disabled");
    hudState.promptHighlight = false;
    hudState.activationDismissed = false;
    hudState.expanded = false;
    const wasPending = hudState.pendingComposerSend || sendPending;
    hudState.pendingComposerSend = false;
    renderHud();

    if (wasPending) {
      const composer = findComposerElement();
      if (composer && readComposerText(composer).trim()) {
        window.requestAnimationFrame(() => {
          setTimeout(() => {
            void triggerNativeSend(composer);
          }, 40);
        });
      }
    }
  }

  function maybeInterceptFirstTurnSend(event, composer) {
    if (!isActiveInstance()) return false;
    if (isDispatchingProgrammaticSend) return false;
    syncConversationRoute();
    consecutiveAutoTurns = 0;

    const userText = readComposerText(composer).trim();
    if (!userText) return false;

    const decision = getConversationDecision();
    if (decision === "disabled") {
      return false;
    }

    if (decision === "undecided" && pageContext.connected) {
      event.preventDefault();
      event.stopImmediatePropagation();
      hudState.pendingComposerSend = true;
      hudState.activationDismissed = false;
      hudState.promptHighlight = true;
      renderHud();
      return true;
    }

    stoppedUntilNextUserMessage = false;
    if (hudState.steps.length > 0 && hudState.status !== "running") {
      hudState.steps = [];
    }

    if (!pageContext.connected || !pageContext.preamble) {
      return false;
    }
    if (conversationHasPreamble()) {
      return false;
    }
    if (userText.includes(CAPABILITY_PREAMBLE_MARKER) || userText.includes(TOOL_RESULT_START)) {
      markConversationInjected();
      return false;
    }

    const picked = pickFirstTurnPreamble(userText);
    if (!picked.preamble) {
      showTransientMessage(
        picked.mode === "user_over_limit"
          ? "内容超过站点单次字数上限，建议分段发送"
          : "输入较长，本轮未附带能力声明",
      );
      return false;
    }

    event.preventDefault();
    event.stopImmediatePropagation();

    const combined = `${picked.preamble}\n\n${userText}`;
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
  function onDocKeydown(e) {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    if (isDispatchingProgrammaticSend) return;
    if (e.key !== "Enter" || e.shiftKey || e.ctrlKey || e.metaKey || e.altKey || e.isComposing) {
      return;
    }
    const composer = findComposerElement();
    if (!composer) return;
    if (e.target !== composer && !composer.contains(e.target)) return;
    maybeInterceptFirstTurnSend(e, composer);
  }
  document.addEventListener("keydown", onDocKeydown, true);

  // Capture user click on Send button
  function onDocClick(e) {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    if (isDispatchingProgrammaticSend) return;
    const composer = findComposerElement();
    if (!composer) return;
    const btn = findSendButton(composer);
    if (!btn || (e.target !== btn && !btn.contains(e.target))) return;
    maybeInterceptFirstTurnSend(e, composer);
  }
  document.addEventListener("click", onDocClick, true);

  function evaluateLatestTurn() {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    syncConversationRoute();
    if (stoppedUntilNextUserMessage) {
      return;
    }
    if (getConversationDecision() !== "enabled") {
      return;
    }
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
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    const hud = document.getElementById("qioqio-page-hud");
    if (
      hud &&
      mutations.every((m) => m.target === hud || hud.contains(m.target))
    ) {
      return;
    }
    scheduleTurnCheck(950);
  });

  function onDomReadyStartObserver() {
    if (isActiveInstance() && document.body) {
      observer.observe(document.body, {
        childList: true,
        subtree: true,
        characterData: true,
      });
    }
  }

  if (document.body) {
    onDomReadyStartObserver();
  } else {
    document.addEventListener("DOMContentLoaded", onDomReadyStartObserver, { once: true });
  }

  async function waitUntilGenerationStops(maxWaitMs = 4000) {
    const deadline = Date.now() + maxWaitMs;
    while (isSiteGenerating() && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 250));
    }
  }

  async function stopAgentRun() {
    stoppedUntilNextUserMessage = true;
    if (settleTimer) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
    clickSiteStopButton();
    hudState.pendingDeliveryText = "";
    hudState.pendingManualTurn = null;
    hudState.pendingWorkspaceTurn = null;
    hudState.pickingWorkspace = false;
    hudState.status = "idle";
    hudState.runningTool = "";
    hudState.message = "已停止当前 Agent";
    hudState.steps = (hudState.steps || []).map((s) =>
      s.status === "pending" || s.status === "running" ? { ...s, status: "stopped" } : s,
    );
    renderHud();
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_STOP_AGENT",
        siteDomain: currentSite().siteDomain,
      });
      if (Array.isArray(res?.pendingApprovals)) {
        hudState.pendingApprovals = res.pendingApprovals;
        renderHud();
      }
    } catch {
      // Ignore transient runtime errors when stopping
    }
  }

  async function handleDeliverResults(msg) {
    if (stoppedUntilNextUserMessage) return;
    const text = String(msg?.text || "");
    if (!text) return;
    await waitUntilGenerationStops(4000);

    const composer = findComposerElement();
    const existing = readComposerText(composer).trim();
    const limit = Number(msg?.maxInputChars || pageContext.maxInputChars) || 30_000;
    if (text.length > limit) {
      hudState.pendingDeliveryText = text;
      hudState.status = "approval";
      hudState.message = "结果超过输入上限，请手动复制处理";
      renderHud();
      return;
    }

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
        const okMsg = msg?.wasCompacted
          ? "结果已按上限压缩，模型可按需续读"
          : "已自动发回工具结果";
        hudState.message = okMsg;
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
                if (hudState.message === okMsg) {
                  hudState.message = "";
                  renderHud();
                }
              }, msg?.wasCompacted ? 3500 : 2200);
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

  function shortDirName(dir) {
    const clean = String(dir || "").trim().replace(/\/+$/, "");
    if (!clean) return "未选择";
    const parts = clean.split("/").filter(Boolean);
    return parts[parts.length - 1] || clean;
  }

  function shortToolName(id) {
    return String(id || "").replace(/^qioqio\./, "");
  }

  function compactApprovalArgs(raw) {
    const clean = String(raw || "").trim();
    if (!clean) return "";
    const stripped = clean.replace(/^目录:\s*\(默认工作区\)\s*\n?/, "").trim();
    return stripped || clean;
  }

  async function selectWorkspaceForTab(dir, { retryPendingTurn = false } = {}) {
    if (!dir) return;
    const pendingTurn = retryPendingTurn ? hudState.pendingWorkspaceTurn : null;
    hudState.pickingWorkspace = true;
    renderHud();
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_SET_WORKSPACE",
        siteDomain: currentSite().siteDomain,
        path: dir,
        persist: false,
      });
      if (res?.ok) {
        pageContext.activeWorkspace = res.path || dir;
        if (Array.isArray(res.workspaceRoots)) {
          pageContext.workspaceRoots = res.workspaceRoots;
        }
        if (pendingTurn) {
          hudState.pendingWorkspaceTurn = null;
          hudState.status = "running";
          hudState.message = "";
          renderHud();
          await chrome.runtime.sendMessage({
            type: "QIOQIO_EXECUTE_TURN_CALLS",
            turnKey: pendingTurn.turnKey,
            calls: pendingTurn.calls,
            siteId: pendingTurn.siteId,
            siteDomain: pendingTurn.siteDomain,
            manual: true,
          });
          return;
        }
        hudState.message = `已切换工作目录：${shortDirName(pageContext.activeWorkspace)}`;
      } else {
        hudState.status = "error";
        hudState.message = res?.error || "设置工作目录失败";
      }
    } catch (err) {
      hudState.status = "error";
      hudState.message = err?.message || "设置工作目录失败";
    } finally {
      hudState.pickingWorkspace = false;
      renderHud();
    }
  }

  async function pickWorkspaceForTab({ retryPendingTurn = false } = {}) {
    if (hudState.pickingWorkspace) return;
    const pendingTurn = retryPendingTurn ? hudState.pendingWorkspaceTurn : null;
    hudState.pickingWorkspace = true;
    renderHud();
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_PICK_WORKSPACE",
        siteDomain: currentSite().siteDomain,
        prompt: "选择本对话的工作目录",
      });
      if (res?.ok && res.path) {
        pageContext.activeWorkspace = res.path;
        if (Array.isArray(res.workspaceRoots)) {
          pageContext.workspaceRoots = res.workspaceRoots;
        }
        if (pendingTurn) {
          hudState.pendingWorkspaceTurn = null;
          hudState.status = "running";
          hudState.message = "";
          renderHud();
          await chrome.runtime.sendMessage({
            type: "QIOQIO_EXECUTE_TURN_CALLS",
            turnKey: pendingTurn.turnKey,
            calls: pendingTurn.calls,
            siteId: pendingTurn.siteId,
            siteDomain: pendingTurn.siteDomain,
            manual: true,
          });
          return;
        }
        hudState.message = `已选定工作目录：${shortDirName(res.path)}`;
      } else if (res && !res.cancelled && !res.ok) {
        hudState.status = "error";
        hudState.message = res.error || "选择工作目录失败";
      }
    } catch (err) {
      hudState.status = "error";
      hudState.message = err?.message || "选择工作目录失败";
    } finally {
      hudState.pickingWorkspace = false;
      renderHud();
    }
  }

  function buildWorkspaceBadgeRow({ retryPendingTurn = false, compact = false } = {}) {
    const wrap = document.createElement("div");
    wrap.className = "ws-bar";
    const info = document.createElement("div");
    info.className = "ws-info";
    const lbl = document.createElement("span");
    lbl.className = "hint";
    lbl.textContent = compact ? "目录" : "工作目录";
    const pathEl = document.createElement("span");
    pathEl.className = "ws-path";
    const active = pageContext.activeWorkspace || "";
    pathEl.textContent = active ? shortDirName(active) : "未选择";
    pathEl.title = active || "选择本对话默认工作目录";
    info.append(lbl, pathEl);

    const pickBtn = document.createElement("button");
    pickBtn.className = "btn";
    pickBtn.textContent = hudState.pickingWorkspace
      ? "选择中…"
      : active
        ? "切换"
        : "选择";
    pickBtn.disabled = hudState.pickingWorkspace;
    pickBtn.addEventListener("click", () => void pickWorkspaceForTab({ retryPendingTurn }));
    wrap.append(info, pickBtn);
    return wrap;
  }

  // ---------- Shadow DOM HUD ----------
  let hudHost = null;
  let hudRoot = null;

  function teardownInstance() {
    if (tornDown) return;
    tornDown = true;
    observer.disconnect();
    if (routeTimerId) {
      clearInterval(routeTimerId);
      routeTimerId = null;
    }
    if (approvalTickerId) {
      clearInterval(approvalTickerId);
      approvalTickerId = null;
    }
    if (settleTimer) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
    document.removeEventListener("keydown", onDocKeydown, true);
    document.removeEventListener("click", onDocClick, true);
    document.removeEventListener("DOMContentLoaded", onDomReadyStartObserver);
    document.removeEventListener("DOMContentLoaded", bootHud);
    window.removeEventListener("popstate", onRouteChange);
    window.removeEventListener("hashchange", onRouteChange);
    window.removeEventListener("qioqio-refresh-context", onRefreshEvent);
    window.removeEventListener("qioqio-instance-replaced", onInstanceReplaced);
    if (hudHost && hudHost.dataset?.[ROOT_INSTANCE_ATTR] === INSTANCE_TOKEN) {
      hudHost.remove();
    }
    hudHost = null;
    hudRoot = null;
  }

  function ensureHud() {
    if (!isActiveInstance()) {
      teardownInstance();
      return null;
    }
    const mountTarget = document.documentElement || document.body;
    if (!mountTarget) return null;

    document.querySelectorAll("#qioqio-page-hud").forEach((node) => {
      if (node !== hudHost || node.dataset?.[ROOT_INSTANCE_ATTR] !== INSTANCE_TOKEN) {
        node.remove();
      }
    });

    if (hudHost && hudRoot) {
      if (!hudHost.isConnected) {
        mountTarget.appendChild(hudHost);
      }
      return hudRoot;
    }

    const host = document.createElement("div");
    host.id = "qioqio-page-hud";
    host.dataset[ROOT_INSTANCE_ATTR] = INSTANCE_TOKEN;
    host.style.cssText =
      "position:fixed;right:16px;bottom:16px;z-index:2147483000;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC',sans-serif;";
    const shadow = host.attachShadow({ mode: "open" });

    const style = document.createElement("style");
    style.textContent = `
      /* BEGIN QIOQIO SHARED TOKENS */
      :host {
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
      }
      @media (prefers-color-scheme: dark) {
        :host {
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
        }
      }
      /* END QIOQIO SHARED TOKENS */
      :host {
        --bg: var(--qio-surface);
        --sunken: var(--qio-sunken);
        --hover: var(--qio-hover);
        --fg: var(--qio-text);
        --fg2: var(--qio-secondary);
        --line: var(--qio-line);
        --line-strong: var(--qio-muted);
        --primary: var(--qio-accent);
        --primary-fg: var(--qio-on-accent);
        --warn: var(--qio-warning);
        --ok: var(--qio-success);
        --err: var(--qio-danger);
        --shadow: 0 12px 32px rgba(0,0,0,0.18);
      }
      @media (prefers-color-scheme: dark) {
        :host { --shadow: 0 12px 32px rgba(0,0,0,0.36); }
      }
      @keyframes qioPopIn {
        from { opacity: 0; transform: translateY(6px) scale(0.98); }
        to { opacity: 1; transform: translateY(0) scale(1); }
      }
      @keyframes qioPulse {
        0%, 100% { box-shadow: 0 0 0 0 rgba(180,105,14,0.45); }
        50% { box-shadow: 0 0 0 4px rgba(180,105,14,0); }
      }
      .wrap { display:flex; flex-direction:column; align-items:flex-end; gap:7px; color:var(--fg); font-size:12px; }
      .enter { animation: qioPopIn 0.16s cubic-bezier(0.16, 1, 0.3, 1); }
      .panel {
        width: 276px;
        max-height: 68vh;
        overflow-y: auto;
        background: var(--bg);
        border: 1px solid var(--line);
        border-radius: 14px;
        box-shadow: var(--shadow);
        padding: 10px;
        display: flex;
        flex-direction: column;
        gap: 6px;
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
        user-select: none;
        -webkit-user-select: none;
        box-shadow: 0 6px 18px rgba(0,0,0,0.14);
        transition: transform 0.12s cubic-bezier(0.2, 0.8, 0.2, 1), background-color 0.14s ease, border-color 0.14s ease, box-shadow 0.14s ease;
      }
      .pill-btn:hover {
        transform: translateY(-1px);
        border-color: var(--line-strong);
        box-shadow: 0 8px 22px rgba(0,0,0,0.18);
      }
      .pill-btn:active { transform: scale(0.95); }
      .pill-btn:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
      .pill-icon {
        width: 17px;
        height: 17px;
        object-fit: contain;
        flex-shrink: 0;
        pointer-events: none;
      }
      .dot { width:7px; height:7px; border-radius:999px; background:var(--fg2); flex-shrink:0; }
      .dot.ok { background:var(--ok); }
      .dot.warn { background:var(--warn); animation: qioPulse 1.6s ease-in-out infinite; }
      .dot.err { background:var(--err); }
      .hdr {
        display:flex; align-items:center; justify-content:space-between;
        font-weight:600; font-size:12px; gap:6px;
        user-select:none; -webkit-user-select:none;
      }
      .hdr-title { display:flex; align-items:center; gap:5px; min-width:0; }
      .badge {
        font-size:10px; font-weight:500; color:var(--fg2);
        background:var(--sunken); border-radius:999px; padding:1px 6px;
      }
      .card { background:var(--sunken); border-radius:9px; padding:7px 8px; display:flex; flex-direction:column; gap:5px; }
      .card-top { display:flex; align-items:center; justify-content:space-between; gap:6px; }
      .card-title { font-weight:600; font-size:11.5px; word-break:break-word; }
      .countdown {
        font-size:10.5px; font-weight:600; color:var(--warn);
        font-variant-numeric: tabular-nums; flex-shrink:0;
      }
      .hint { font-size:11px; color:var(--fg2); }
      .pre {
        margin:0; padding:5px 7px; border-radius:6px; background:var(--bg); border:1px solid var(--line);
        font-family:ui-monospace,Menlo,monospace; font-size:10.5px; line-height:1.35;
        white-space:pre-wrap; word-break:break-word; max-height:76px; overflow-y:auto;
      }
      .row { display:flex; flex-wrap:wrap; gap:4px; align-items:center; }
      .btn {
        border:1px solid var(--line); border-radius:6px; padding:4px 8px; font-size:11px;
        font-weight:500; background:var(--bg); color:var(--fg); cursor:pointer;
        user-select:none; -webkit-user-select:none;
        transition: transform 0.12s cubic-bezier(0.2, 0.8, 0.2, 1), background-color 0.14s ease, border-color 0.14s ease, box-shadow 0.14s ease, opacity 0.14s ease;
      }
      .btn:hover:not(:disabled) { background: var(--hover); border-color: var(--line-strong); }
      .btn:active:not(:disabled) { transform: scale(0.95); }
      .btn:focus-visible { outline: 2px solid var(--primary); outline-offset: 1px; }
      .btn:disabled { opacity: 0.55; cursor: not-allowed; }
      .btn-primary { background:var(--primary); color:var(--primary-fg); border-color:transparent; }
      .btn-primary:hover:not(:disabled) { background:var(--primary); border-color:transparent; opacity:0.92; box-shadow: 0 2px 8px rgba(0,0,0,0.14); }
      .btn-subtle { padding:3px 7px; font-size:10.5px; color:var(--fg2); }
      .btn-danger {
        background: rgba(184, 56, 44, 0.12);
        color: var(--err);
        border-color: rgba(184, 56, 44, 0.36);
      }
      .btn-danger:hover:not(:disabled) { background: rgba(184, 56, 44, 0.22); border-color: rgba(184, 56, 44, 0.52); }
      .pill-row { display:flex; align-items:center; gap:6px; }
      .pill-stop {
        display:inline-flex; align-items:center; gap:4px;
        padding:5px 10px; border-radius:999px;
        border:1px solid rgba(184, 56, 44, 0.45);
        background: var(--bg); color: var(--err);
        font-size:11.5px; font-weight:600; cursor:pointer;
        user-select:none; -webkit-user-select:none;
        box-shadow: 0 6px 18px rgba(0,0,0,0.14);
        transition: transform 0.12s cubic-bezier(0.2, 0.8, 0.2, 1), background-color 0.14s ease, box-shadow 0.14s ease;
      }
      .pill-stop:hover { background: rgba(184, 56, 44, 0.12); transform: translateY(-1px); }
      .pill-stop:active { transform: scale(0.95); }
      .pill-stop:focus-visible { outline: 2px solid var(--err); outline-offset: 2px; }
      .prompt-card {
        width: 256px;
        background: var(--bg);
        border: 1px solid var(--line);
        border-radius: 14px;
        box-shadow: var(--shadow);
        padding: 10px;
        display:flex;
        flex-direction:column;
        gap:7px;
      }
      .prompt-card.highlight {
        border-color: var(--warn);
        box-shadow: 0 10px 30px rgba(180,105,14,0.28);
      }
      .step-list { display:flex; flex-direction:column; gap:4px; }
      .step-item {
        display:flex; align-items:center; justify-content:space-between; gap:6px;
        font-size:11px; padding:4px 6px; border-radius:6px; background:var(--bg); border:1px solid var(--line);
      }
      .step-name { font-weight:500; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
      .step-tag { font-size:10px; color:var(--fg2); flex-shrink:0; font-variant-numeric: tabular-nums; }
      .step-tag.ok { color:var(--ok); }
      .step-tag.err { color:var(--err); }
      .step-tag.run { color:var(--warn); }
      .ws-bar {
        display:flex; align-items:center; justify-content:space-between; gap:6px;
        padding:4px 7px; border-radius:8px; background:var(--bg); border:1px solid var(--line);
      }
      .ws-info { display:flex; align-items:center; gap:5px; min-width:0; flex:1; }
      .ws-path {
        font-size:11px; font-weight:500; color:var(--fg);
        overflow:hidden; text-overflow:ellipsis; white-space:nowrap;
      }
      .row-wrap { display:flex; flex-wrap:wrap; align-items:center; gap:4px; }
      .btn-chip { padding:2px 7px; font-size:10.5px; border-radius:999px; }
      @media (prefers-reduced-motion: reduce) {
        .enter, .dot.warn { animation: none; }
        .pill-btn, .pill-stop, .btn { transition: none; }
        .pill-btn:hover, .pill-btn:active, .pill-stop:hover, .pill-stop:active, .btn:active:not(:disabled) { transform: none; }
      }
    `;
    const container = document.createElement("div");
    container.className = "wrap";
    shadow.append(style, container);
    mountTarget.appendChild(host);
    hudHost = host;
    hudRoot = container;
    return hudRoot;
  }

  function updateApprovalCountdownsInPlace() {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    if (!hudRoot) return;
    const now = Date.now();
    hudRoot.querySelectorAll("[data-approval-expires-at]").forEach((el) => {
      const exp = Number(el.getAttribute("data-approval-expires-at"));
      if (Number.isFinite(exp) && exp > 0) {
        el.textContent = `${Math.max(0, Math.ceil((exp - now) / 1000))}s`;
      }
    });
  }

  function ensureApprovalTicker(count) {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    if (count > 0) {
      if (!approvalTickerId) {
        approvalTickerId = window.setInterval(updateApprovalCountdownsInPlace, 1000);
      }
    } else if (approvalTickerId) {
      clearInterval(approvalTickerId);
      approvalTickerId = null;
    }
  }

  function renderHud() {
    const container = ensureHud();
    if (!container) return;
    container.replaceChildren();

    const approvals = hudState.pendingApprovals.length
      ? hudState.pendingApprovals
      : pageContext.pendingApprovals || [];
    ensureApprovalTicker(approvals.length);

    const decision = getConversationDecision();
    const canStop =
      hudState.status === "running" ||
      approvals.length > 0 ||
      Boolean(hudState.pendingWorkspaceTurn) ||
      Boolean(hudState.pendingManualTurn) ||
      Boolean(hudState.pendingDeliveryText) ||
      (decision === "enabled" && isSiteGenerating());

    const hasActionable =
      approvals.length > 0 ||
      Boolean(hudState.pendingWorkspaceTurn) ||
      Boolean(hudState.pendingManualTurn) ||
      Boolean(hudState.pendingDeliveryText) ||
      hudState.status === "running" ||
      hudState.status === "error";

    const showActivationBubble =
      pageContext.connected &&
      decision === "undecided" &&
      !hasActionable &&
      !hudState.activationDismissed;

    const showPanel =
      hasActionable ||
      (hudState.expanded && !(pageContext.connected && decision === "undecided"));

    const surfaceMode = showPanel ? "panel" : showActivationBubble ? "bubble" : "none";
    const animateEnter = surfaceMode !== "none" && surfaceMode !== lastSurfaceMode;
    lastSurfaceMode = surfaceMode;

    if (showPanel) {
      const panel = document.createElement("div");
      panel.className = animateEnter ? "panel enter" : "panel";

      const hdr = document.createElement("div");
      hdr.className = "hdr";
      const hdrLeft = document.createElement("div");
      hdrLeft.className = "hdr-title";
      const title = document.createElement("span");
      title.textContent = !pageContext.connected
        ? "QioQio · 未连接"
        : decision === "disabled"
          ? "QioQio · 未接管"
          : "QioQio";
      hdrLeft.appendChild(title);
      if (pageContext.connected && decision === "enabled") {
        const capBadge = document.createElement("span");
        capBadge.className = "badge";
        capBadge.textContent = `${pageContext.selectedToolsCount + pageContext.selectedSkillsCount}`;
        capBadge.title = `已选 ${pageContext.selectedToolsCount + pageContext.selectedSkillsCount} 项能力`;
        hdrLeft.appendChild(capBadge);
      }

      const hdrRight = document.createElement("div");
      hdrRight.className = "row";
      if (canStop) {
        const stopHdrBtn = document.createElement("button");
        stopHdrBtn.className = "btn btn-danger";
        stopHdrBtn.textContent = "停止";
        stopHdrBtn.addEventListener("click", () => void stopAgentRun());
        hdrRight.appendChild(stopHdrBtn);
      }
      const closeBtn = document.createElement("button");
      closeBtn.className = "btn btn-subtle";
      closeBtn.textContent = "收起";
      closeBtn.addEventListener("click", () => {
        hudState.expanded = false;
        if (!approvals.length && hudState.status !== "running") {
          hudState.message = "";
        }
        renderHud();
      });
      hdrRight.appendChild(closeBtn);
      hdr.append(hdrLeft, hdrRight);
      panel.appendChild(hdr);

      if (!pageContext.connected && !pageContext.loggedIn) {
        const loginCard = document.createElement("div");
        loginCard.className = "card";
        const lt = document.createElement("div");
        lt.className = "card-title";
        lt.textContent = "连接桌面端";
        const loginBtn = document.createElement("button");
        loginBtn.className = "btn btn-primary";
        loginBtn.textContent = hudState.loginPending ? "等待确认…" : "一键登录";
        loginBtn.disabled = hudState.loginPending;
        loginBtn.addEventListener("click", () => {
          hudState.loginPending = true;
          renderHud();
          chrome.runtime
            .sendMessage({ type: "QIOQIO_PAIRING_START", browserHint: navigator.userAgent || "" })
            .then((res) => {
              if (!res?.ok) {
                hudState.loginPending = false;
                hudState.message = res?.error || "唤起桌面端失败";
                renderHud();
              }
            })
            .catch(() => {
              hudState.loginPending = false;
              renderHud();
            });
        });
        loginCard.append(lt, loginBtn);
        panel.appendChild(loginCard);
      }

      const suppressMsg =
        Array.isArray(hudState.steps) && hudState.steps.length > 0 && hudState.status === "running";
      if (hudState.message && !suppressMsg) {
        const msgEl = document.createElement("div");
        msgEl.className = "hint";
        msgEl.textContent = hudState.message;
        panel.appendChild(msgEl);
      }

      if (Array.isArray(hudState.steps) && hudState.steps.length > 0) {
        const stepCard = document.createElement("div");
        stepCard.className = "card";
        const stepList = document.createElement("div");
        stepList.className = "step-list";
        for (const step of hudState.steps) {
          const item = document.createElement("div");
          item.className = "step-item";
          const left = document.createElement("span");
          left.className = "step-name";
          const sName = shortToolName(step.name);
          left.textContent = step.argsSummary ? `${sName} · ${step.argsSummary}` : sName;
          left.title = step.argsSummary ? `${step.name} · ${step.argsSummary}` : step.name;
          const tag = document.createElement("span");
          tag.className = `step-tag ${
            step.status === "ok"
              ? "ok"
              : step.status === "error" || step.status === "stopped"
                ? "err"
                : step.status === "running"
                  ? "run"
                  : ""
          }`;
          tag.textContent =
            step.status === "ok"
              ? step.durationMs
                ? `${step.durationMs}ms`
                : "完成"
              : step.status === "running"
                ? "执行中"
                : step.status === "stopped"
                  ? "已停止"
                  : step.status === "error"
                    ? "失败"
                    : "等待";
          item.append(left, tag);
          stepList.appendChild(item);
        }
        stepCard.appendChild(stepList);
        panel.appendChild(stepCard);
      }

      const nowMs = Date.now();
      for (const ap of approvals) {
        const isWorkspaceGrant = ap.capabilityKind === "workspace_root";
        const remainingSec = ap.expiresAt ? Math.max(0, Math.ceil((ap.expiresAt - nowMs) / 1000)) : null;
        const isBusy = pendingDecisionIds.has(ap.approvalId);

        const card = document.createElement("div");
        card.className = "card";
        const top = document.createElement("div");
        top.className = "card-top";
        const ct = document.createElement("div");
        ct.className = "card-title";
        const rawLabel = ap.capabilityName || shortToolName(ap.capabilityId);
        ct.textContent = isWorkspaceGrant ? "允许访问目录" : `确认 · ${shortToolName(rawLabel)}`;
        ct.title = [ap.capabilityId, ap.sideEffectsHint].filter(Boolean).join(" — ");
        top.appendChild(ct);
        if (remainingSec !== null) {
          const timerEl = document.createElement("span");
          timerEl.className = "countdown";
          timerEl.setAttribute("data-approval-expires-at", String(ap.expiresAt));
          timerEl.textContent = `${remainingSec}s`;
          top.appendChild(timerEl);
        }
        card.appendChild(top);

        const compactArgs = compactApprovalArgs(ap.argumentsSummary);
        if (compactArgs) {
          const pre = document.createElement("pre");
          pre.className = "pre";
          pre.textContent = compactArgs;
          card.appendChild(pre);
        }
        const actions = document.createElement("div");
        actions.className = "row";
        const btnDefs = isWorkspaceGrant
          ? [
              ["allow_persist", "加入白名单", "btn btn-primary"],
              ["allow_session", "本对话", "btn"],
              ["allow_once", "本次", "btn"],
              ["deny_once", "拒绝", "btn"],
            ]
          : [
              ["allow_once", "本次", "btn btn-primary"],
              ["allow_session", "本对话", "btn"],
              ["allow_persist", "始终", "btn"],
              ["deny_once", "拒绝", "btn"],
            ];
        for (const [decisionKind, label, cls] of btnDefs) {
          const b = document.createElement("button");
          b.className = cls;
          b.textContent = isBusy ? "…" : label;
          b.disabled = isBusy;
          b.addEventListener("click", () => {
            if (pendingDecisionIds.has(ap.approvalId)) return;
            pendingDecisionIds.add(ap.approvalId);
            b.textContent = "处理中…";
            actions.querySelectorAll("button").forEach((btn) => {
              btn.disabled = true;
            });
            chrome.runtime
              .sendMessage({
                type: "QIOQIO_DECIDE_APPROVAL",
                approvalId: ap.approvalId,
                decision: decisionKind,
              })
              .then((res) => {
                pendingDecisionIds.delete(ap.approvalId);
                if (res?.pendingApprovals) {
                  hudState.pendingApprovals = res.pendingApprovals;
                }
                renderHud();
              })
              .catch(() => {
                pendingDecisionIds.delete(ap.approvalId);
                renderHud();
              });
          });
          actions.appendChild(b);
        }
        card.appendChild(actions);
        panel.appendChild(card);
      }

      if (hudState.pendingWorkspaceTurn) {
        const turn = hudState.pendingWorkspaceTurn;
        const card = document.createElement("div");
        card.className = "card";
        const ct = document.createElement("div");
        ct.className = "card-title";
        ct.textContent = "选择工作目录";
        const hint = document.createElement("div");
        hint.className = "hint";
        hint.textContent = "请选择本对话要访问的文件夹";
        card.append(ct, hint);

        const quickRoots = (pageContext.workspaceRoots || []).slice(0, 3);
        if (quickRoots.length > 0) {
          const chips = document.createElement("div");
          chips.className = "row-wrap";
          for (const rootDir of quickRoots) {
            const chip = document.createElement("button");
            chip.className = "btn btn-chip";
            chip.textContent = shortDirName(rootDir);
            chip.title = rootDir;
            chip.disabled = hudState.pickingWorkspace;
            chip.addEventListener("click", () =>
              void selectWorkspaceForTab(rootDir, { retryPendingTurn: true }),
            );
            chips.appendChild(chip);
          }
          card.appendChild(chips);
        }

        const wRow = document.createElement("div");
        wRow.className = "row";
        const pickBtn = document.createElement("button");
        pickBtn.className = "btn btn-primary";
        pickBtn.textContent = hudState.pickingWorkspace ? "选择中…" : "选择目录";
        pickBtn.disabled = hudState.pickingWorkspace;
        pickBtn.addEventListener("click", () =>
          void pickWorkspaceForTab({ retryPendingTurn: true }),
        );
        const skipBtn = document.createElement("button");
        skipBtn.className = "btn";
        skipBtn.textContent = "跳过";
        skipBtn.disabled = hudState.pickingWorkspace;
        skipBtn.addEventListener("click", () => {
          const pending = hudState.pendingWorkspaceTurn;
          hudState.pendingWorkspaceTurn = null;
          hudState.status = "running";
          hudState.message = "";
          renderHud();
          if (pending) {
            chrome.runtime
              .sendMessage({
                type: "QIOQIO_EXECUTE_TURN_CALLS",
                turnKey: pending.turnKey,
                calls: pending.calls,
                siteId: pending.siteId,
                siteDomain: pending.siteDomain,
                manual: true,
                allowWorkspaceError: true,
              })
              .catch(() => {});
          }
        });
        wRow.append(pickBtn, skipBtn);
        card.appendChild(wRow);
        panel.appendChild(card);
      }

      if (hudState.pendingManualTurn) {
        const turn = hudState.pendingManualTurn;
        const card = document.createElement("div");
        card.className = "card";
        const ct = document.createElement("div");
        ct.className = "card-title";
        ct.textContent = `待执行 (${turn.calls.length})`;
        const runBtn = document.createElement("button");
        runBtn.className = "btn btn-primary";
        runBtn.textContent = "执行";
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
        sendNowBtn.textContent = "发送结果";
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
        copyBtn.textContent = hudState.copiedNotice ? "已复制" : "复制";
        copyBtn.addEventListener("click", () => {
          void navigator.clipboard.writeText(hudState.pendingDeliveryText);
          hudState.copiedNotice = true;
          renderHud();
          setTimeout(() => {
            if (!isActiveInstance()) return;
            hudState.copiedNotice = false;
            renderHud();
          }, 1200);
        });
        row.append(sendNowBtn, copyBtn);
        card.appendChild(row);
        panel.appendChild(card);
      }

      if (hudState.expanded) {
        if (pageContext.connected && decision === "disabled") {
          const reEnableBtn = document.createElement("button");
          reEnableBtn.className = "btn btn-primary";
          reEnableBtn.textContent = "恢复接管";
          reEnableBtn.addEventListener("click", () => void enableConversation());
          panel.appendChild(reEnableBtn);
        }

        if (decision === "enabled") {
          panel.appendChild(
            buildWorkspaceBadgeRow({ retryPendingTurn: Boolean(hudState.pendingWorkspaceTurn) }),
          );

          const quickRow = document.createElement("div");
          quickRow.className = "row";
          const disableConvBtn = document.createElement("button");
          disableConvBtn.className = "btn btn-subtle";
          disableConvBtn.textContent = "停止接管";
          disableConvBtn.addEventListener("click", () => disableConversation());
          quickRow.appendChild(disableConvBtn);
          panel.appendChild(quickRow);
        }
      }

      container.appendChild(panel);
    } else if (showActivationBubble) {
      const bubble = document.createElement("div");
      bubble.className = `prompt-card${animateEnter ? " enter" : ""}${hudState.promptHighlight ? " highlight" : ""}`;
      const bt = document.createElement("div");
      bt.className = "card-title";
      bt.textContent = hudState.pendingComposerSend
        ? "启用并发送？"
        : "本对话启用 QioQio？";
      const bRow = document.createElement("div");
      bRow.className = "row";
      const yesBtn = document.createElement("button");
      yesBtn.className = "btn btn-primary";
      yesBtn.textContent = hudState.pendingComposerSend ? "启用并发送" : "启用";
      yesBtn.addEventListener("click", () => void enableConversation());
      const noBtn = document.createElement("button");
      noBtn.className = "btn";
      noBtn.textContent = hudState.pendingComposerSend ? "直接发送" : "暂不";
      noBtn.addEventListener("click", () => disableConversation());
      bRow.append(yesBtn, noBtn);
      bubble.append(bt, buildWorkspaceBadgeRow({ compact: true }), bRow);
      container.appendChild(bubble);
    }

    const pillRow = document.createElement("div");
    pillRow.className = "pill-row";

    if (canStop) {
      const stopPill = document.createElement("button");
      stopPill.className = "pill-stop";
      stopPill.textContent = "■ 停止";
      stopPill.title = "停止当前对话工具调用";
      stopPill.addEventListener("click", (e) => {
        e.stopPropagation();
        void stopAgentRun();
      });
      pillRow.appendChild(stopPill);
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
          : decision === "enabled"
            ? "ok"
            : ""
    }`;
    const txt = document.createElement("span");
    txt.textContent = !pageContext.connected
      ? "未连接"
      : approvals.length > 0
        ? `待确认 (${approvals.length})`
        : hudState.status === "running"
          ? "执行中"
          : decision === "disabled"
            ? "未接管"
            : decision === "undecided"
              ? "待确认"
              : `已就绪 (${total})`;
    pill.append(dot, txt);
    pill.addEventListener("click", () => {
      if (pageContext.connected && decision === "undecided" && !hasActionable) {
        hudState.activationDismissed = !hudState.activationDismissed;
        hudState.expanded = false;
      } else {
        hudState.expanded = !hudState.expanded;
      }
      renderHud();
    });
    pillRow.appendChild(pill);
    container.appendChild(pillRow);
  }

  const retryDelaysMs = [600, 1400, 2600];

  async function refreshPageContext(force = false, attempt = 0) {
    try {
      const site = currentSite();
      const ctx = await chrome.runtime.sendMessage({
        type: "QIOQIO_GET_PAGE_CONTEXT",
        force,
        siteLabel: site.label,
        siteDomain: site.siteDomain,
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
    if (!isActiveInstance()) {
      teardownInstance();
      return false;
    }
    if (!message || typeof message !== "object") return false;

    if (message.type === "QIOQIO_PING") {
      sendResponse({ ok: true, id: INSTANCE_TOKEN });
      return false;
    }

    if (message.type === "QIOQIO_SCAN_PAGE") {
      sendResponse({
        ok: true,
        siteId: currentSite().siteId,
        host: HOST,
        isGenerating: isSiteGenerating(),
        text: extractRecentAssistantText(),
      });
      return false;
    }

    if (message.type === "QIOQIO_FILL_COMPOSER") {
      if (getConversationDecision() === "undecided") {
        void enableConversation();
      }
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
      if (pageContext.connected) {
        hudState.loginPending = false;
      }
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_HUD_STATE") {
      if (message.status) hudState.status = message.status;
      if (message.message !== undefined) hudState.message = message.message;
      if (message.runningTool !== undefined) hudState.runningTool = message.runningTool;
      if (Array.isArray(message.steps)) hudState.steps = message.steps;
      if (Array.isArray(message.pendingApprovals)) {
        const nextIds = new Set(message.pendingApprovals.map((a) => a.approvalId));
        const hasNewApproval = message.pendingApprovals.some(
          (a) => !knownApprovalIds.has(a.approvalId),
        );
        knownApprovalIds = nextIds;
        hudState.pendingApprovals = message.pendingApprovals;
        if (hasNewApproval && message.pendingApprovals.length > 0) {
          hudState.expanded = true;
        }
      }
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_AGENT_STOPPED") {
      stoppedUntilNextUserMessage = true;
      clickSiteStopButton();
      hudState.pendingDeliveryText = "";
      hudState.pendingManualTurn = null;
      hudState.pendingWorkspaceTurn = null;
      hudState.pickingWorkspace = false;
      hudState.status = "idle";
      hudState.runningTool = "";
      hudState.message = "已停止当前 Agent";
      if (Array.isArray(message.steps)) {
        hudState.steps = message.steps;
      }
      if (Array.isArray(message.pendingApprovals)) {
        hudState.pendingApprovals = message.pendingApprovals;
        knownApprovalIds = new Set(message.pendingApprovals.map((a) => a.approvalId));
      }
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_HUD_NEED_WORKSPACE") {
      hudState.pendingWorkspaceTurn = {
        turnKey: message.turnKey,
        calls: message.calls || [],
        siteId: message.siteId || currentSite().siteId,
        siteDomain: message.siteDomain || currentSite().siteDomain,
        failedTool: message.failedTool || "",
      };
      hudState.status = "approval";
      hudState.message = message.message || "需要选择本对话的工作目录";
      hudState.expanded = true;
      renderHud();
      return false;
    }

    if (message.type === "QIOQIO_HUD_PENDING_CALLS") {
      hudState.pendingWorkspaceTurn = null;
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
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    ensureHud();
    renderHud();
    void refreshPageContext(false, 0);
  }

  function onRouteChange() {
    syncConversationRoute();
  }

  function onRefreshEvent() {
    if (!isActiveInstance()) {
      teardownInstance();
      return;
    }
    ensureHud();
    renderHud();
    void refreshPageContext(false, 0);
  }

  function onInstanceReplaced(event) {
    if (event?.detail?.token && event.detail.token !== INSTANCE_TOKEN) {
      teardownInstance();
    }
  }

  routeTimerId = window.setInterval(syncConversationRoute, 700);
  window.addEventListener("popstate", onRouteChange);
  window.addEventListener("hashchange", onRouteChange);
  window.addEventListener("qioqio-refresh-context", onRefreshEvent);
  window.addEventListener("qioqio-instance-replaced", onInstanceReplaced);

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bootHud, { once: true });
  } else {
    bootHud();
  }
})();

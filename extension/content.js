/**
 * QioQio 网页协作扩展 Content Script（严格只读观测 + 人工触发填入输入框）
 *
 * 设计约束：
 * - 不注入页面主世界脚本，不劫持 fetch/XHR/WebSocket 原型；
 * - 不伪造请求或计算 PoW，不自动点击发送按钮；
 * - 仅响应侧边栏扩展指令或只读检测最新助手输出里的 QioQio 工具调用标记。
 */
(() => {
  const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
  const HOST = window.location.hostname.toLowerCase();

  function currentSiteId() {
    if (HOST === "chat.deepseek.com" || HOST.endsWith(".deepseek.com")) {
      return "deepseek";
    }
    if (HOST === "chatgpt.com" || HOST === "chat.openai.com" || HOST.endsWith(".chatgpt.com")) {
      return "chatgpt";
    }
    if (HOST === "gemini.google.com") {
      return "gemini";
    }
    return "unknown";
  }

  function extractLatestAssistantText() {
    const site = currentSiteId();
    let nodes = [];

    if (site === "deepseek") {
      nodes = Array.from(
        document.querySelectorAll(
          ".ds-markdown, [class*='ds-markdown'], [data-message-author-role='assistant']",
        ),
      );
    } else if (site === "chatgpt") {
      nodes = Array.from(
        document.querySelectorAll("[data-message-author-role='assistant'] .markdown, [data-message-author-role='assistant']"),
      );
    } else if (site === "gemini") {
      nodes = Array.from(
        document.querySelectorAll("model-response message-content, .model-response-text, message-content"),
      );
    }

    const withMarker = nodes
      .map((el) => (el?.innerText || el?.textContent || "").trim())
      .filter(Boolean);

    if (withMarker.length > 0) {
      // Combine the last few assistant nodes (up to 6) so multi-turn or multi-block replies are captured.
      return withMarker.slice(-6).join("\n\n");
    }

    // Safe fallback: scan visible main area if site updated DOM classes
    const main = document.querySelector("main") || document.body;
    const text = (main?.innerText || "").trim();
    return text.slice(-16000);
  }

  function findComposerElement() {
    const site = currentSiteId();
    if (site === "deepseek") {
      return (
        document.querySelector("textarea#chat-input") ||
        document.querySelector("textarea[placeholder]") ||
        document.querySelector("textarea")
      );
    }
    if (site === "chatgpt") {
      return (
        document.querySelector("#prompt-textarea[contenteditable='true']") ||
        document.querySelector("textarea#prompt-textarea") ||
        document.querySelector("div[contenteditable='true'][role='textbox']") ||
        document.querySelector("textarea")
      );
    }
    if (site === "gemini") {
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
      const nextValue = append && existing.trim() ? `${existing.replace(/\s+$/, "")}\n\n${text}` : text;
      setNativeTextareaValue(el, nextValue);
      return { ok: true };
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
        const inserted = document.execCommand("insertText", false, append && existing ? text : nextValue);
        if (!inserted) {
          el.textContent = nextValue;
        }
      } catch {
        el.textContent = nextValue;
      }
      el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
      return { ok: true };
    }

    return { ok: false, reason: "当前输入框不支持自动填入，请使用「复制」" };
  }

  let lastNotifiedText = "";
  let scanTimer = null;

  function scheduleScanNotification() {
    if (scanTimer) return;
    scanTimer = window.setTimeout(() => {
      scanTimer = null;
      const text = extractLatestAssistantText();
      if (!text.includes(TOOL_CALL_START) || text === lastNotifiedText) {
        return;
      }
      lastNotifiedText = text;
      chrome.runtime
        .sendMessage({
          type: "QIOQIO_PAGE_TOOL_CALLS",
          siteId: currentSiteId(),
          host: HOST,
          text,
        })
        .catch(() => {});
    }, 400);
  }

  const observer = new MutationObserver(() => {
    scheduleScanNotification();
  });

  if (document.body) {
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
    });
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message !== "object") return false;
    if (message.type === "QIOQIO_SCAN_PAGE") {
      const text = extractLatestAssistantText();
      sendResponse({
        ok: true,
        siteId: currentSiteId(),
        host: HOST,
        text,
      });
      return false;
    }
    if (message.type === "QIOQIO_FILL_COMPOSER") {
      const res = fillComposer(String(message.text || ""), message.append !== false);
      sendResponse(res);
      return false;
    }
    return false;
  });
})();

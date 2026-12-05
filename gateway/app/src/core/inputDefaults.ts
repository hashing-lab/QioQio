/**
 * 全局文本输入默认策略：禁止自动首字母大写（autoCapitalize="none"）、
 * 禁止自动更正（autoCorrect="off"）及拼写检查干扰（spellCheck=false）。
 */

export const NON_TEXT_INPUT_TYPES = new Set([
  "file",
  "checkbox",
  "radio",
  "range",
  "color",
  "hidden",
  "button",
  "submit",
  "reset",
  "image",
]);

function isEditableTarget(el: Element): boolean {
  const tag = el.tagName?.toUpperCase();
  if (tag === "TEXTAREA") return true;
  if (tag === "INPUT") {
    const type = (el.getAttribute("type") ?? "text").trim().toLowerCase();
    return !NON_TEXT_INPUT_TYPES.has(type);
  }
  const ce = el.getAttribute("contenteditable");
  return ce !== null && ce.trim().toLowerCase() !== "false";
}

export function applyNoAutoCapitalizeToElement(el: Element): void {
  if (!isEditableTarget(el)) return;
  if (el.getAttribute("data-allow-autocapitalize") === "true") return;

  if (el.getAttribute("autocapitalize") !== "none") {
    el.setAttribute("autocapitalize", "none");
  }
  if (el.getAttribute("autocorrect") !== "off") {
    el.setAttribute("autocorrect", "off");
  }
  if (el.getAttribute("spellcheck") !== "false") {
    el.setAttribute("spellcheck", "false");
  }
  const anyEl = el as unknown as {
    autocapitalize?: string;
    spellcheck?: boolean;
  };
  try {
    if ("autocapitalize" in anyEl && anyEl.autocapitalize !== "none") {
      anyEl.autocapitalize = "none";
    }
    if ("spellcheck" in anyEl && anyEl.spellcheck !== false) {
      anyEl.spellcheck = false;
    }
  } catch {
    /* read-only property in mock element */
  }
}

export function applyNoAutoCapitalizeInTree(root: ParentNode | Element): void {
  if ("tagName" in root) {
    applyNoAutoCapitalizeToElement(root);
  }
  if (typeof root.querySelectorAll === "function") {
    const nodes = root.querySelectorAll("input, textarea, [contenteditable]");
    for (let i = 0; i < nodes.length; i += 1) {
      applyNoAutoCapitalizeToElement(nodes[i]);
    }
  }
}

let defaultsInstalled = false;

export function initGlobalInputDefaults(): () => void {
  if (typeof document === "undefined") {
    return () => {};
  }
  applyNoAutoCapitalizeInTree(document.documentElement);
  if (defaultsInstalled) {
    return () => {};
  }
  defaultsInstalled = true;

  const onFocusIn = (e: Event) => {
    if (e.target && typeof (e.target as Element).getAttribute === "function") {
      applyNoAutoCapitalizeToElement(e.target as Element);
    }
  };
  document.addEventListener("focusin", onFocusIn, true);

  let observer: MutationObserver | null = null;
  if (typeof MutationObserver !== "undefined" && document.documentElement) {
    observer = new MutationObserver((mutations) => {
      for (const m of mutations) {
        for (let i = 0; i < m.addedNodes.length; i += 1) {
          const node = m.addedNodes[i];
          if (node.nodeType === 1) {
            applyNoAutoCapitalizeInTree(node as Element);
          }
        }
      }
    });
    observer.observe(document.documentElement, { childList: true, subtree: true });
  }

  return () => {
    document.removeEventListener("focusin", onFocusIn, true);
    observer?.disconnect();
    defaultsInstalled = false;
  };
}

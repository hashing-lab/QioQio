/**
 * Pure ES research helpers, URL/compliance guards, challenge detector,
 * DOM extractors, TabPoolManager, and browser research task executors.
 *
 * Compliance invariants:
 * - Antigravity (`antigravity` / `agy`) is unconditionally rejected everywhere.
 * - Never solves, clicks through, waits out, or bypasses CAPTCHAs, Turnstile,
 *   PoW challenges, anti-bot gates, or login walls; always returns
 *   `{ status: "human_action_required", challenge: { kind, url, tabId } }`.
 * - Enforces loopback/RFC1918/link-local/cloud-metadata/non-HTTP(S) hard blocks
 *   and high-sensitivity domain/path guards mirroring `research_broker.rs`.
 */

import { getSiteSpec, SUPPORTED_SITES } from "./protocol.js";

export const RESEARCH_GROUP_TITLE = "QioQio Research";
export const RESEARCH_GROUP_COLOR = "blue";
export const MAX_RESEARCH_TABS = 3;
export const MAX_COMPLETE_PAYLOAD_BYTES = 4 * 1024 * 1024;

export const ALLOWED_WEB_AI_SITES = Object.freeze([
  "deepseek",
  "perplexity",
  "kimi",
  "chatgpt",
  "claude",
  "gemini",
  "qwen",
  "doubao",
  "yuanbao",
  "grok",
]);

const WEB_AI_FRESH_URLS = Object.freeze({
  deepseek: "https://chat.deepseek.com/",
  perplexity: "https://www.perplexity.ai/",
  kimi: "https://kimi.moonshot.cn/",
  chatgpt: "https://chatgpt.com/",
  claude: "https://claude.ai/new",
  gemini: "https://gemini.google.com/app",
  qwen: "https://chat.qwen.ai/",
  doubao: "https://www.doubao.com/chat/",
  yuanbao: "https://yuanbao.tencent.com/",
  grok: "https://grok.com/",
});

const INTERNAL_TLDS = [".corp", ".internal", ".lan", ".local", ".home.arpa"];

const SENSITIVE_MAIL_HOSTS = [
  "outlook.live.com",
  "outlook.office.com",
  "outlook.office365.com",
  "mail.google.com",
  "mail.qq.com",
  "mail.163.com",
  "gmail.com",
];

const SENSITIVE_CLOUD_HOSTS = [
  "console.aws.amazon.com",
  "console.cloud.google.com",
  "portal.azure.com",
  "dash.cloudflare.com",
  "ram.console.aliyun.com",
];

const SENSITIVE_VAULT_HOSTS = ["vault.bitwarden.com", "my.1password.com"];

const SENSITIVE_PAYMENT_HOSTS = ["paypal.com", "stripe.com", "alipay.com"];

const SENSITIVE_PATH_PREFIXES = [
  "/billing",
  "/settings/tokens",
  "/settings/keys",
  "/account/security",
];

const SERP_ENGINES = new Set(["google", "bing", "duckduckgo"]);

const SKIP_ELEMENT_TAGS = new Set([
  "SCRIPT",
  "STYLE",
  "NOSCRIPT",
  "SVG",
  "IFRAME",
  "NAV",
  "FOOTER",
  "HEADER",
  "ASIDE",
  "FORM",
  "TEMPLATE",
  "BUTTON",
]);

/**
 * Returns true if a site identifier references forbidden Antigravity / `agy`.
 * @param {string | undefined | null} site
 */
export function isForbiddenWebAiSite(site) {
  const norm = String(site || "").trim().toLowerCase();
  return norm === "antigravity" || norm === "agy" || norm.includes("antigravity");
}

function isAntigravityHost(host) {
  if (!host) return false;
  if (host.includes("antigravity")) return true;
  return host.split(".").some((label) => label === "agy");
}

function hostMatchesDomain(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

function parseIpv4Octets(host) {
  const parts = host.split(".");
  if (parts.length !== 4) return null;
  const octets = [];
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null;
    const n = Number(part);
    if (!Number.isInteger(n) || n < 0 || n > 255) return null;
    octets.push(n);
  }
  return octets;
}

function isHardBlockedIpv4Octets([a, b, c, d]) {
  if (a === 127) return true; // 127.0.0.0/8 loopback
  if (a === 0 && b === 0 && c === 0 && d === 0) return true; // 0.0.0.0
  if (a === 10) return true; // 10.0.0.0/8 RFC1918
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12 RFC1918
  if (a === 192 && b === 168) return true; // 192.168.0.0/16 RFC1918
  if (a === 169 && b === 254) return true; // 169.254.0.0/16 link-local / cloud metadata
  if (a === 100 && b === 100 && c === 100 && d === 200) return true; // Alibaba Cloud metadata
  return false;
}

function isHardBlockedIpv6(rawHost) {
  const host = rawHost.toLowerCase();
  if (!host.includes(":")) return false;
  if (host === "::1" || host === "::" || host === "0:0:0:0:0:0:0:1" || host === "0:0:0:0:0:0:0:0") {
    return true;
  }
  // Link-local fe80::/10 (fe80..febf) and ULA fc00::/7 (fc00..fdff)
  if (/^fe[89ab][0-9a-f]:/i.test(host) || /^f[cd][0-9a-f]{2}:/i.test(host)) {
    return true;
  }
  // IPv4-mapped IPv6 in dotted form (::ffff:127.0.0.1)
  const mappedDotted = host.match(/^::ffff:(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})$/);
  if (mappedDotted) {
    const octets = parseIpv4Octets(mappedDotted[1]);
    return Boolean(octets && isHardBlockedIpv4Octets(octets));
  }
  // IPv4-mapped IPv6 in normalized WHATWG URL hex form (::ffff:7f00:1)
  const mappedHex = host.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/);
  if (mappedHex) {
    const hi = parseInt(mappedHex[1], 16);
    const lo = parseInt(mappedHex[2], 16);
    return isHardBlockedIpv4Octets([(hi >> 8) & 0xff, hi & 0xff, (lo >> 8) & 0xff, lo & 0xff]);
  }
  return false;
}

/**
 * Mirrors Rust `check_target_url` guard: hard-blocks loopback/RFC1918/metadata/
 * non-HTTP(S)/Antigravity, and blocks high-sensitivity domains/paths with
 * `requiresApproval: true`.
 *
 * @param {string} rawUrl
 * @param {string[]} [customBlockedDomains]
 */
export function isSensitiveOrBlockedUrl(rawUrl, customBlockedDomains = []) {
  const trimmed = String(rawUrl || "").trim();
  if (!trimmed || /[\x00-\x1f\x7f]/.test(trimmed)) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: "",
      reason: "invalid or empty URL",
    };
  }

  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: "",
      reason: "malformed URL",
    };
  }

  const scheme = parsed.protocol.replace(/:$/, "").toLowerCase();
  if (scheme !== "http" && scheme !== "https") {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: scheme,
      reason: `non-HTTP(S) scheme '${scheme}' is blocked`,
    };
  }

  if (parsed.username || parsed.password) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: parsed.hostname.toLowerCase(),
      reason: "URLs with embedded credentials are blocked",
    };
  }

  const host = parsed.hostname
    .toLowerCase()
    .replace(/^\[|\]$/g, "")
    .replace(/\.+$/, "");

  if (!host) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: "",
      reason: "empty host",
    };
  }

  if (isAntigravityHost(host)) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "antigravity_forbidden",
      domain: host,
      reason: "Antigravity is forbidden (QioQio 不支持滥用)",
    };
  }

  if (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host === "metadata.google.internal" ||
    host === "metadata.goog"
  ) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: host,
      reason: "loopback or cloud metadata host is blocked",
    };
  }

  const ipv4 = parseIpv4Octets(host);
  if ((ipv4 && isHardBlockedIpv4Octets(ipv4)) || isHardBlockedIpv6(host)) {
    return {
      blocked: true,
      hardBlocked: true,
      requiresApproval: false,
      code: "blocked_url",
      domain: host,
      reason: "private, loopback, link-local, or cloud metadata IP is blocked",
    };
  }

  const customList = Array.isArray(customBlockedDomains) ? customBlockedDomains : [];
  for (const item of customList) {
    const dom = String(item || "").trim().toLowerCase().replace(/^\.+|\.+$/g, "");
    if (dom && hostMatchesDomain(host, dom)) {
      return {
        blocked: true,
        hardBlocked: false,
        requiresApproval: true,
        code: "sensitive_domain_blocked",
        domain: host,
        reason: "domain is in user blocked list",
      };
    }
  }

  if (INTERNAL_TLDS.some((tld) => host.endsWith(tld))) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "internal network TLD requires explicit approval",
    };
  }

  if (host.startsWith("mail.") || SENSITIVE_MAIL_HOSTS.some((d) => hostMatchesDomain(host, d))) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "mail service domain requires explicit approval",
    };
  }

  if (SENSITIVE_CLOUD_HOSTS.some((d) => hostMatchesDomain(host, d))) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "cloud management console requires explicit approval",
    };
  }

  if (SENSITIVE_VAULT_HOSTS.some((d) => hostMatchesDomain(host, d))) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "password manager domain requires explicit approval",
    };
  }

  if (
    host.startsWith("bank") ||
    host.includes(".bank") ||
    SENSITIVE_PAYMENT_HOSTS.some((d) => hostMatchesDomain(host, d))
  ) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "banking or payment domain requires explicit approval",
    };
  }

  const pathname = (parsed.pathname || "/").toLowerCase();
  const hitSensitivePath = SENSITIVE_PATH_PREFIXES.some(
    (prefix) =>
      pathname === prefix ||
      pathname.startsWith(`${prefix}/`) ||
      (prefix !== "/billing" && pathname.includes(prefix)),
  );
  if (hitSensitivePath) {
    return {
      blocked: true,
      hardBlocked: false,
      requiresApproval: true,
      code: "sensitive_domain_blocked",
      domain: host,
      reason: "account security or billing path requires explicit approval",
    };
  }

  return { blocked: false, hardBlocked: false, requiresApproval: false, domain: host };
}

/**
 * Honestly detect CAPTCHA, Turnstile/PoW anti-bot challenges, or login walls.
 * Never clicks, solves, waits out, or bypasses any challenge.
 *
 * @param {{ url?: string, title?: string, bodyText?: string, htmlSnippet?: string }} signals
 * @returns {{ kind: "captcha" | "challenge" | "login_wall", url: string } | null}
 */
export function detectChallengeSignals(signals = {}) {
  const url = String(signals.url || "").trim();
  const title = String(signals.title || "").trim();
  const bodyText = String(signals.bodyText || "").trim();
  const htmlSnippet = String(signals.htmlSnippet || "");

  const urlLower = url.toLowerCase();
  const titleLower = title.toLowerCase();
  const textLower = bodyText.toLowerCase();
  const htmlLower = htmlSnippet.toLowerCase();

  // 1. CAPTCHA indicators (reCAPTCHA / hCaptcha / Google sorry / slider verification)
  if (
    urlLower.includes("/sorry/") ||
    urlLower.includes("recaptcha") ||
    urlLower.includes("hcaptcha") ||
    urlLower.includes("/captcha") ||
    htmlLower.includes("g-recaptcha") ||
    htmlLower.includes("recaptcha/api") ||
    htmlLower.includes("h-captcha") ||
    htmlLower.includes("hcaptcha.com") ||
    textLower.includes("i'm not a robot") ||
    textLower.includes("i am not a robot") ||
    textLower.includes("complete the captcha") ||
    textLower.includes("verify you are human") ||
    textLower.includes("unusual traffic from your computer network") ||
    textLower.includes("人机验证") ||
    textLower.includes("滑块验证")
  ) {
    return { kind: "captcha", url };
  }

  // 2. Cloudflare Turnstile / anti-bot / PoW challenge gates
  if (
    urlLower.includes("/cdn-cgi/challenge-platform") ||
    urlLower.includes("__cf_chl_") ||
    titleLower === "just a moment..." ||
    titleLower.includes("attention required! | cloudflare") ||
    htmlLower.includes("cf-turnstile") ||
    htmlLower.includes("challenges.cloudflare.com") ||
    htmlLower.includes("altcha-widget") ||
    textLower.includes("checking your browser before accessing") ||
    textLower.includes("enable javascript and cookies to continue") ||
    textLower.includes("verify you are not a bot") ||
    textLower.includes("ddos-guard") ||
    (textLower.includes("proof of work") && bodyText.length < 1_000)
  ) {
    return { kind: "challenge", url };
  }

  // 3. Login wall detection (URL path, explicit login title, or short gated page)
  let pathname = "";
  try {
    pathname = new URL(url).pathname.toLowerCase();
  } catch {
    pathname = urlLower;
  }
  const loginPath =
    /(^|\/)(login|signin|sign-in|log-in|servicelogin|oauth\/authorize)(\/|$)/.test(pathname) ||
    urlLower.includes("accounts.google.com/v3/signin");
  const loginTitle = /^(sign in|log in|login|登录|用户登录)\b/.test(titleLower);
  const shortGatedPrompt =
    bodyText.length < 600 &&
    (textLower.includes("sign in to continue") ||
      textLower.includes("log in to continue") ||
      textLower.includes("please log in") ||
      textLower.includes("please sign in") ||
      textLower.includes("登录以继续") ||
      textLower.includes("请先登录") ||
      textLower.includes("登录后查看"));

  if (loginPath || loginTitle || shortGatedPrompt) {
    return { kind: "login_wall", url };
  }

  return null;
}

function decodeBase64UrlToUtf8(input) {
  let b64 = String(input || "").replace(/-/g, "+").replace(/_/g, "/");
  while (b64.length % 4 !== 0) {
    b64 += "=";
  }
  if (typeof atob === "function") {
    const bin = atob(b64);
    const bytes = Uint8Array.from(bin, (ch) => ch.charCodeAt(0));
    return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
  }
  if (typeof Buffer !== "undefined") {
    return Buffer.from(b64, "base64").toString("utf8");
  }
  return "";
}

function isHttpUrl(candidate) {
  try {
    const u = new URL(candidate);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

/**
 * Unwrap Google `/url?q=...`, Bing `bing.com/ck/a` base64 `u=a1...`,
 * and DuckDuckGo `/l/?uddg=...` redirect URLs into canonical target URLs.
 *
 * @param {string} rawUrl
 * @returns {string}
 */
export function unwrapSearchRedirectUrl(rawUrl) {
  const trimmed = String(rawUrl || "").trim();
  if (!trimmed) return "";

  const normalized = trimmed.startsWith("//") ? `https:${trimmed}` : trimmed;
  let parsed;
  try {
    parsed = new URL(normalized);
  } catch {
    return trimmed;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return trimmed;
  }

  const host = parsed.hostname.toLowerCase();
  const path = parsed.pathname.toLowerCase();

  // Google redirect: /url?q=https://... or /url?url=https://...
  if ((host === "google.com" || host.endsWith(".google.com")) && path === "/url") {
    const target = parsed.searchParams.get("q") || parsed.searchParams.get("url") || "";
    if (isHttpUrl(target)) return target;
  }

  // Bing redirect: bing.com/ck/a?...&u=a1<base64url>
  if ((host === "bing.com" || host.endsWith(".bing.com")) && path.startsWith("/ck/a")) {
    const uParam = parsed.searchParams.get("u") || "";
    if (uParam.startsWith("a1") && uParam.length > 2) {
      try {
        const decoded = decodeBase64UrlToUtf8(uParam.slice(2)).trim();
        if (isHttpUrl(decoded)) return decoded;
      } catch {
        // Fall through to original URL
      }
    }
  }

  // DuckDuckGo redirect: duckduckgo.com/l/?uddg=https%3A%2F%2F...
  if (
    (host === "duckduckgo.com" || host.endsWith(".duckduckgo.com")) &&
    (path === "/l/" || path === "/l")
  ) {
    const target = parsed.searchParams.get("uddg") || "";
    if (isHttpUrl(target)) return target;
  }

  return parsed.href;
}

/**
 * Build a search URL for a supported SERP engine.
 * @param {string} engine
 * @param {string} query
 */
export function buildSerpUrl(engine, query) {
  const eng = SERP_ENGINES.has(String(engine || "").toLowerCase())
    ? String(engine).toLowerCase()
    : "google";
  const q = encodeURIComponent(String(query || "").trim());
  if (eng === "bing") return `https://www.bing.com/search?q=${q}`;
  if (eng === "duckduckgo") return `https://duckduckgo.com/?q=${q}`;
  return `https://www.google.com/search?q=${q}`;
}

function isHiddenNode(node) {
  if (!node || typeof node !== "object") return false;
  const tag = String(node.tagName || "").toUpperCase();
  if (SKIP_ELEMENT_TAGS.has(tag)) return true;
  if (node.hidden === true) return true;
  if (typeof node.getAttribute === "function") {
    if (node.getAttribute("aria-hidden") === "true") return true;
    if (node.getAttribute("hidden") !== null && node.getAttribute("hidden") !== undefined) {
      return true;
    }
    const role = String(node.getAttribute("role") || "").toLowerCase();
    if (role === "navigation" || role === "banner" || role === "contentinfo") return true;
    const styleAttr = String(node.getAttribute("style") || "").toLowerCase();
    if (/display\s*:\s*none|visibility\s*:\s*hidden/.test(styleAttr)) return true;
  }
  if (node.style) {
    if (String(node.style.display || "").toLowerCase() === "none") return true;
    if (String(node.style.visibility || "").toLowerCase() === "hidden") return true;
  }
  if (typeof globalThis.getComputedStyle === "function" && node.nodeType === 1) {
    try {
      const cs = globalThis.getComputedStyle(node);
      if (cs?.display === "none" || cs?.visibility === "hidden") return true;
    } catch {
      // Ignore detached / mock nodes
    }
  }
  return false;
}

function extractVisibleText(node) {
  if (!node) return "";
  if (node.nodeType === 3) {
    return String(node.textContent || "");
  }
  if (isHiddenNode(node)) return "";
  const children = node.childNodes;
  if (children && children.length > 0) {
    let acc = "";
    for (const child of children) {
      acc += extractVisibleText(child);
    }
    return acc;
  }
  return String(node.textContent || "");
}

function cleanInlineText(text) {
  return String(text || "").replace(/\s+/g, " ").trim();
}

function isInternalSearchEngineUrl(engine, url) {
  try {
    const host = new URL(url).hostname.toLowerCase();
    if (engine === "google" && (host === "google.com" || host.endsWith(".google.com"))) {
      return true;
    }
    if (engine === "bing" && (host === "bing.com" || host.endsWith(".bing.com"))) {
      return true;
    }
    if (
      engine === "duckduckgo" &&
      (host === "duckduckgo.com" || host.endsWith(".duckduckgo.com"))
    ) {
      return true;
    }
    return false;
  } catch {
    return true;
  }
}

/**
 * Parse a Google / Bing / DuckDuckGo SERP DOM document into deduplicated hits.
 * Works with both browser `Document` and lightweight mock DOM objects in Node.
 *
 * @param {string} engine
 * @param {any} doc
 * @param {number} [maxResults]
 */
export function parseSerpDocument(engine, doc, maxResults = 10) {
  if (!doc || typeof doc.querySelectorAll !== "function") return [];
  const eng = SERP_ENGINES.has(String(engine || "").toLowerCase())
    ? String(engine).toLowerCase()
    : "google";
  const cap = Math.max(1, Math.min(30, Number(maxResults) || 10));

  const selectorMap = {
    google: {
      cards: "div.g, div[data-sokoban-container], div.MjjYud",
      link: "a[href]",
      title: "h3, a[href]",
      snippet: ".VwiC3b, [data-sncf], .IsZvec, .s3v9rd",
    },
    bing: {
      cards: "li.b_algo",
      link: "h2 a[href], a[href]",
      title: "h2, h2 a[href]",
      snippet: ".b_caption p, .b_algoSlug, p",
    },
    duckduckgo: {
      cards: "article[data-testid='result'], .result, .results_links",
      link: "a[data-testid='result-title-a'], h2 a[href], a.result__a",
      title: "a[data-testid='result-title-a'], h2, a.result__a",
      snippet: "[data-result='snippet'], .result__snippet, p",
    },
  };

  const cfg = selectorMap[eng];
  const cards = Array.from(doc.querySelectorAll(cfg.cards));
  const seenUrls = new Set();
  const hits = [];

  for (const card of cards) {
    if (hits.length >= cap) break;
    if (isHiddenNode(card)) continue;

    const linkEl = typeof card.querySelector === "function" ? card.querySelector(cfg.link) : null;
    if (!linkEl || isHiddenNode(linkEl)) continue;

    const rawHref =
      typeof linkEl.getAttribute === "function" ? linkEl.getAttribute("href") : linkEl.href;
    const url = unwrapSearchRedirectUrl(rawHref || "");
    if (!isHttpUrl(url) || isInternalSearchEngineUrl(eng, url)) continue;
    const guard = isSensitiveOrBlockedUrl(url);
    if (guard.hardBlocked) continue;
    if (seenUrls.has(url)) continue;

    const titleEl =
      (typeof card.querySelector === "function" ? card.querySelector(cfg.title) : null) || linkEl;
    const title = cleanInlineText(extractVisibleText(titleEl));
    if (!title) continue;

    const snippetEl =
      typeof card.querySelector === "function" ? card.querySelector(cfg.snippet) : null;
    const snippet = snippetEl && !isHiddenNode(snippetEl)
      ? cleanInlineText(extractVisibleText(snippetEl))
      : "";

    seenUrls.add(url);
    hits.push({ title, url, snippet });
  }

  return hits;
}

/**
 * Convert a DOM document into clean readable Markdown, stripping scripts, styles,
 * nav/footer chrome, and hidden (`display:none`/`visibility:hidden`/`aria-hidden`) nodes.
 *
 * @param {any} doc
 * @param {string} [baseUrl]
 * @returns {{ title: string, markdown: string, links: Array<{ title: string, url: string }> }}
 */
export function extractReadableMarkdown(doc, baseUrl = "") {
  if (!doc) return { title: "", markdown: "", links: [] };
  const title = cleanInlineText(doc.title || "");
  const root =
    (typeof doc.querySelector === "function" &&
      (doc.querySelector("article") ||
        doc.querySelector("main") ||
        doc.querySelector("[role='main']") ||
        doc.querySelector(".markdown-body"))) ||
    doc.body ||
    doc;

  const links = [];
  const seenLinks = new Set();
  const blocks = [];

  function resolveHref(rawHref) {
    const trimmed = String(rawHref || "").trim();
    if (!trimmed) return "";
    try {
      const resolved = baseUrl ? new URL(trimmed, baseUrl) : new URL(trimmed);
      if (resolved.protocol !== "http:" && resolved.protocol !== "https:") return "";
      const guard = isSensitiveOrBlockedUrl(resolved.href);
      if (guard.hardBlocked) return "";
      return resolved.href;
    } catch {
      return "";
    }
  }

  function collectInline(node) {
    if (!node) return "";
    if (node.nodeType === 3) return String(node.textContent || "");
    if (isHiddenNode(node)) return "";
    const tag = String(node.tagName || "").toUpperCase();
    if (tag === "BR") return "\n";
    if (tag === "A") {
      const text = cleanInlineText(extractVisibleText(node));
      const rawHref =
        typeof node.getAttribute === "function" ? node.getAttribute("href") : node.href;
      const href = resolveHref(rawHref);
      if (href && text && !seenLinks.has(href) && links.length < 80) {
        seenLinks.add(href);
        links.push({ title: text, url: href });
      }
      return href && text ? `[${text}](${href})` : text;
    }
    if (tag === "CODE") {
      const code = String(node.textContent || "").trim();
      return code ? `\`${code}\`` : "";
    }
    const children = node.childNodes;
    if (children && children.length > 0) {
      let out = "";
      for (const child of children) {
        out += collectInline(child);
      }
      return out;
    }
    return String(node.textContent || "");
  }

  function walk(node) {
    if (!node || isHiddenNode(node)) return;
    if (node.nodeType === 3) {
      const txt = cleanInlineText(node.textContent);
      if (txt) blocks.push(txt);
      return;
    }
    const tag = String(node.tagName || "").toUpperCase();
    if (/^H[1-6]$/.test(tag)) {
      const level = Number(tag.slice(1));
      const txt = cleanInlineText(collectInline(node));
      if (txt) blocks.push(`${"#".repeat(level)} ${txt}`);
      return;
    }
    if (tag === "PRE") {
      const code = String(node.textContent || "").trimEnd();
      if (code.trim()) blocks.push(`\`\`\`\n${code}\n\`\`\``);
      return;
    }
    if (tag === "BLOCKQUOTE") {
      const txt = cleanInlineText(collectInline(node));
      if (txt) blocks.push(`> ${txt}`);
      return;
    }
    if (tag === "LI") {
      const txt = cleanInlineText(collectInline(node));
      if (txt) blocks.push(`- ${txt}`);
      return;
    }
    if (tag === "P") {
      const txt = cleanInlineText(collectInline(node));
      if (txt) blocks.push(txt);
      return;
    }
    const children = node.childNodes;
    if (children && children.length > 0) {
      for (const child of children) {
        walk(child);
      }
    } else {
      const txt = cleanInlineText(node.textContent);
      if (txt) blocks.push(txt);
    }
  }

  walk(root);
  const markdown = blocks
    .join("\n\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();

  return { title, markdown, links };
}

/**
 * Manages background research tabs inside a collapsed Chrome Tab Group
 * (`"QioQio Research"`, color `"blue"`, strictly `active: false`, max concurrency 3).
 */
export class TabPoolManager {
  constructor(options = {}) {
    this.maxConcurrency = Math.max(1, Number(options.maxConcurrency) || MAX_RESEARCH_TABS);
    this.groupTitle = options.groupTitle || RESEARCH_GROUP_TITLE;
    this.groupColor = options.groupColor || RESEARCH_GROUP_COLOR;
    this.chromeApi = options.chromeApi || globalThis.chrome;
    this.activeTabs = new Set();
    this.waitQueue = [];
    this.groupId = null;
  }

  get activeCount() {
    return this.activeTabs.size;
  }

  async _acquireSlot() {
    if (this.activeTabs.size < this.maxConcurrency) {
      return;
    }
    await new Promise((resolve) => {
      this.waitQueue.push(resolve);
    });
  }

  _releaseSlot() {
    if (this.waitQueue.length > 0 && this.activeTabs.size < this.maxConcurrency) {
      const next = this.waitQueue.shift();
      next();
    }
  }

  async _attachToResearchGroup(tabId) {
    const api = this.chromeApi;
    if (!api?.tabs?.group) return null;

    if (this.groupId !== null && api.tabGroups?.get) {
      try {
        await api.tabGroups.get(this.groupId);
      } catch {
        this.groupId = null;
      }
    }

    try {
      if (this.groupId !== null) {
        this.groupId = await api.tabs.group({ groupId: this.groupId, tabIds: [tabId] });
      } else {
        this.groupId = await api.tabs.group({ tabIds: [tabId] });
      }
    } catch {
      // Retry by creating a fresh group if the old group closed concurrently.
      try {
        this.groupId = await api.tabs.group({ tabIds: [tabId] });
      } catch {
        this.groupId = null;
      }
    }

    if (this.groupId !== null && api.tabGroups?.update) {
      try {
        await api.tabGroups.update(this.groupId, {
          title: this.groupTitle,
          color: this.groupColor,
          collapsed: true,
        });
      } catch {
        // Ignore if browser rejects group metadata update
      }
    }
    return this.groupId;
  }

  /**
   * Open a strictly background (`active: false`) tab inside the collapsed research group.
   * @param {string} url
   */
  async acquireTab(url) {
    await this._acquireSlot();
    const api = this.chromeApi;
    if (!api?.tabs?.create) {
      this._releaseSlot();
      throw new Error("chrome.tabs.create is unavailable");
    }

    let tab;
    try {
      tab = await api.tabs.create({ url, active: false });
    } catch (err) {
      this._releaseSlot();
      throw err;
    }

    const tabId = tab?.id;
    if (tabId === undefined || tabId === null) {
      this._releaseSlot();
      throw new Error("failed to create research tab");
    }

    this.activeTabs.add(tabId);
    const groupId = await this._attachToResearchGroup(tabId);
    return { tabId, groupId, url: tab.url || url };
  }

  /**
   * Release concurrency slot and close temporary tab unless `keepOpen: true`
   * (used exclusively when `human_action_required` so the user may intervene).
   */
  async releaseTab(tabId, { keepOpen = false } = {}) {
    this.activeTabs.delete(tabId);
    if (!keepOpen && this.chromeApi?.tabs?.remove) {
      try {
        await this.chromeApi.tabs.remove(tabId);
      } catch {
        // Tab may have been closed manually by user
      }
    }
    this._releaseSlot();
  }

  async closeAll() {
    const ids = Array.from(this.activeTabs);
    this.activeTabs.clear();
    if (this.chromeApi?.tabs?.remove) {
      await Promise.all(ids.map((id) => this.chromeApi.tabs.remove(id).catch(() => {})));
    }
    while (this.waitQueue.length > 0) {
      const next = this.waitQueue.shift();
      next();
    }
  }
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForTabComplete(chromeApi, tabId, timeoutMs = 20_000) {
  if (!chromeApi?.tabs?.get) return;
  try {
    const current = await chromeApi.tabs.get(tabId);
    if (current?.status === "complete") return;
  } catch {
    return;
  }
  if (!chromeApi?.tabs?.onUpdated?.addListener) {
    await delay(Math.min(500, timeoutMs));
    return;
  }
  await new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      chromeApi.tabs.onUpdated.removeListener(onUpdated);
      resolve();
    };
    const onUpdated = (updatedId, changeInfo) => {
      if (updatedId === tabId && changeInfo?.status === "complete") {
        finish();
      }
    };
    const timer = setTimeout(finish, timeoutMs);
    chromeApi.tabs.onUpdated.addListener(onUpdated);
  });
}

async function runPageScript(chromeApi, tabId, func, args = []) {
  if (!chromeApi?.scripting?.executeScript) {
    throw new Error("chrome.scripting.executeScript is unavailable");
  }
  const results = await chromeApi.scripting.executeScript({
    target: { tabId },
    func,
    args,
  });
  return results?.[0]?.result ?? null;
}

// Self-contained DOM snapshot collector executed inside target page isolated world.
function pageCaptureSerp(engine, maxResults) {
  const skipTags = new Set([
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "SVG",
    "IFRAME",
    "NAV",
    "FOOTER",
    "HEADER",
    "ASIDE",
    "FORM",
    "TEMPLATE",
  ]);
  const isHidden = (el) => {
    if (!el || el.nodeType !== 1) return false;
    if (skipTags.has(el.tagName)) return true;
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return true;
    const cs = window.getComputedStyle(el);
    return cs.display === "none" || cs.visibility === "hidden";
  };
  const visibleText = (el) => {
    if (!el || isHidden(el)) return "";
    return (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
  };

  const selectors = {
    google: {
      cards: "div.g, div[data-sokoban-container], div.MjjYud",
      link: "a[href]",
      title: "h3, a[href]",
      snippet: ".VwiC3b, [data-sncf], .IsZvec, .s3v9rd",
    },
    bing: {
      cards: "li.b_algo",
      link: "h2 a[href], a[href]",
      title: "h2, h2 a[href]",
      snippet: ".b_caption p, .b_algoSlug, p",
    },
    duckduckgo: {
      cards: "article[data-testid='result'], .result, .results_links",
      link: "a[data-testid='result-title-a'], h2 a[href], a.result__a",
      title: "a[data-testid='result-title-a'], h2, a.result__a",
      snippet: "[data-result='snippet'], .result__snippet, p",
    },
  };
  const cfg = selectors[engine] || selectors.google;
  const rawHits = [];
  for (const card of document.querySelectorAll(cfg.cards)) {
    if (rawHits.length >= maxResults * 2) break;
    if (isHidden(card)) continue;
    const link = card.querySelector(cfg.link);
    if (!link || isHidden(link)) continue;
    const href = link.getAttribute("href") || link.href || "";
    const titleEl = card.querySelector(cfg.title) || link;
    const snippetEl = card.querySelector(cfg.snippet);
    rawHits.push({
      title: visibleText(titleEl),
      href,
      snippet: snippetEl ? visibleText(snippetEl) : "",
    });
  }
  return {
    url: window.location.href,
    title: document.title || "",
    bodyText: (document.body?.innerText || "").slice(0, 4_000),
    htmlSnippet: (document.documentElement?.outerHTML || "").slice(0, 6_000),
    rawHits,
  };
}

// Self-contained readable Markdown extractor executed inside target page isolated world.
function pageExtractReadable() {
  const skipTags = new Set([
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "SVG",
    "IFRAME",
    "NAV",
    "FOOTER",
    "HEADER",
    "ASIDE",
    "FORM",
    "TEMPLATE",
    "BUTTON",
  ]);
  const isHidden = (el) => {
    if (!el || el.nodeType !== 1) return false;
    if (skipTags.has(el.tagName)) return true;
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return true;
    const role = (el.getAttribute("role") || "").toLowerCase();
    if (role === "navigation" || role === "banner" || role === "contentinfo") return true;
    const cs = window.getComputedStyle(el);
    return cs.display === "none" || cs.visibility === "hidden";
  };
  const root =
    document.querySelector("article") ||
    document.querySelector("main") ||
    document.querySelector("[role='main']") ||
    document.querySelector(".markdown-body") ||
    document.body;

  const links = [];
  const seen = new Set();
  const blocks = [];

  const clean = (s) => String(s || "").replace(/\s+/g, " ").trim();
  const inlineText = (node) => {
    if (!node) return "";
    if (node.nodeType === 3) return node.textContent || "";
    if (isHidden(node)) return "";
    const tag = node.tagName;
    if (tag === "BR") return "\n";
    if (tag === "A") {
      const label = clean(node.innerText || node.textContent);
      const href = node.href || "";
      if (href && /^https?:\/\//i.test(href) && label && !seen.has(href) && links.length < 80) {
        seen.add(href);
        links.push({ title: label, url: href });
      }
      return href && /^https?:\/\//i.test(href) && label ? `[${label}](${href})` : label;
    }
    if (tag === "CODE") {
      const c = (node.textContent || "").trim();
      return c ? `\`${c}\`` : "";
    }
    let acc = "";
    for (const ch of node.childNodes) acc += inlineText(ch);
    return acc;
  };
  const walk = (node) => {
    if (!node || isHidden(node)) return;
    if (node.nodeType === 3) {
      const t = clean(node.textContent);
      if (t) blocks.push(t);
      return;
    }
    const tag = node.tagName;
    if (/^H[1-6]$/.test(tag)) {
      const t = clean(inlineText(node));
      if (t) blocks.push(`${"#".repeat(Number(tag[1]))} ${t}`);
      return;
    }
    if (tag === "PRE") {
      const c = (node.textContent || "").trimEnd();
      if (c.trim()) blocks.push(`\`\`\`\n${c}\n\`\`\``);
      return;
    }
    if (tag === "BLOCKQUOTE") {
      const t = clean(inlineText(node));
      if (t) blocks.push(`> ${t}`);
      return;
    }
    if (tag === "LI") {
      const t = clean(inlineText(node));
      if (t) blocks.push(`- ${t}`);
      return;
    }
    if (tag === "P") {
      const t = clean(inlineText(node));
      if (t) blocks.push(t);
      return;
    }
    for (const ch of node.childNodes) walk(ch);
  };
  if (root) walk(root);

  return {
    url: window.location.href,
    title: document.title || "",
    bodyText: (document.body?.innerText || "").slice(0, 4_000),
    htmlSnippet: (document.documentElement?.outerHTML || "").slice(0, 6_000),
    markdown: blocks.join("\n\n").replace(/\n{3,}/g, "\n\n").trim(),
    links,
  };
}

// Self-contained Web AI composer submission WITHOUT QioQio capability preamble.
function pageSubmitWebAiQuery(siteId, queryText) {
  // Mark QioQio content script decision disabled on this background research tab so it never injects tool preamble.
  try {
    const key = "qioqio_conv_decisions_v1";
    const map = JSON.parse(window.sessionStorage.getItem(key) || "{}");
    map[`${window.location.hostname.toLowerCase()}:${window.location.pathname || "/"}`] = "disabled";
    window.sessionStorage.setItem(key, JSON.stringify(map));
  } catch {
    // Ignore storage errors
  }

  const snapshot = {
    url: window.location.href,
    title: document.title || "",
    bodyText: (document.body?.innerText || "").slice(0, 4_000),
    htmlSnippet: (document.documentElement?.outerHTML || "").slice(0, 6_000),
  };

  const findComposer = () => {
    const selectorsBySite = {
      deepseek: ["textarea#chat-input", "textarea[placeholder]", "div[contenteditable='true'][role='textbox']"],
      chatgpt: ["#prompt-textarea[contenteditable='true']", "textarea#prompt-textarea", "div[contenteditable='true'][role='textbox']"],
      claude: ["div.ProseMirror[contenteditable='true']", "[contenteditable='true'][role='textbox']"],
      gemini: ["rich-textarea .ql-editor[contenteditable='true']", ".ql-editor[contenteditable='true']"],
      perplexity: ["textarea[placeholder]", "div[contenteditable='true'][role='textbox']", "textarea"],
    };
    const list = [
      ...(selectorsBySite[siteId] || []),
      "textarea",
      "[contenteditable='true'][role='textbox']",
      "[contenteditable='true']",
    ];
    for (const sel of list) {
      const el = document.querySelector(sel);
      if (el) return el;
    }
    return null;
  };

  const composer = findComposer();
  if (!composer) {
    return { submitted: false, reason: "composer_not_found", snapshot };
  }

  composer.focus();
  if (composer.tagName === "TEXTAREA" || composer.tagName === "INPUT") {
    const proto = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value");
    if (proto?.set) proto.set.call(composer, queryText);
    else composer.value = queryText;
    composer.dispatchEvent(new Event("input", { bubbles: true }));
    composer.dispatchEvent(new Event("change", { bubbles: true }));
  } else if (composer.isContentEditable) {
    composer.textContent = queryText;
    composer.dispatchEvent(
      new InputEvent("input", { bubbles: true, inputType: "insertText", data: queryText }),
    );
  } else {
    return { submitted: false, reason: "unsupported_composer", snapshot };
  }

  const sendSelectors = [
    "button[data-testid='send-button']",
    "button[data-testid='composer-send-button']",
    "button[aria-label*='Submit' i]",
    "button[aria-label*='Send' i]",
    "button[aria-label*='发送']",
    "button[type='submit']",
  ];
  let clicked = false;
  for (const sel of sendSelectors) {
    const btn = document.querySelector(sel);
    if (btn && !btn.disabled && btn.getAttribute("aria-disabled") !== "true") {
      btn.click();
      clicked = true;
      break;
    }
  }
  if (!clicked) {
    const opts = { key: "Enter", code: "Enter", keyCode: 13, which: 13, bubbles: true, cancelable: true };
    composer.dispatchEvent(new KeyboardEvent("keydown", opts));
    composer.dispatchEvent(new KeyboardEvent("keyup", opts));
  }
  return { submitted: true, snapshot };
}

// Self-contained Web AI answer + citation harvester.
function pageHarvestWebAiResponse(siteId) {
  const stopSelectors = [
    "button[data-testid='stop-button']",
    "button[aria-label*='Stop' i]",
    "button[aria-label*='停止']",
    "[role='button'][aria-label*='Stop' i]",
  ];
  const isGenerating = stopSelectors.some((sel) => {
    const el = document.querySelector(sel);
    if (!el) return false;
    const cs = window.getComputedStyle(el);
    return cs.display !== "none" && cs.visibility !== "hidden";
  });

  const msgSelectorsBySite = {
    deepseek: ".ds-markdown, [class*='ds-markdown'], [data-message-author-role='assistant']",
    chatgpt: "[data-message-author-role='assistant'] .markdown, [data-message-author-role='assistant']",
    claude: "[data-testid='assistant-message'], .font-claude-message",
    gemini: "model-response message-content, .model-response-text",
    perplexity: ".prose, [class*='prose'], main article, main",
  };
  const nodes = Array.from(
    document.querySelectorAll(
      msgSelectorsBySite[siteId] || "[data-message-author-role='assistant'], [class*='markdown'], article",
    ),
  );
  const latest = nodes.length > 0 ? nodes[nodes.length - 1] : null;
  const answerText = (latest?.innerText || latest?.textContent || "").trim();

  const citations = [];
  const seen = new Set();
  const scope = latest || document.querySelector("main") || document.body;
  if (scope) {
    for (const a of scope.querySelectorAll("a[href]")) {
      const href = a.href || "";
      if (!/^https?:\/\//i.test(href) || seen.has(href)) continue;
      seen.add(href);
      const label = (a.innerText || a.textContent || a.title || "").replace(/\s+/g, " ").trim();
      citations.push({ title: label || href, url: href, snippet: "" });
      if (citations.length >= 40) break;
    }
  }

  return {
    url: window.location.href,
    title: document.title || "",
    bodyText: (document.body?.innerText || "").slice(0, 4_000),
    htmlSnippet: (document.documentElement?.outerHTML || "").slice(0, 6_000),
    isGenerating,
    answerText,
    citations,
  };
}

/**
 * Execute a `serp_search` task in a background tab inside `"QioQio Research"`.
 */
export async function executeSerpSearch(tabPool, task, opts = {}) {
  const engine = SERP_ENGINES.has(String(task?.engine || "").toLowerCase())
    ? String(task.engine).toLowerCase()
    : "google";
  const maxResults = Math.max(1, Math.min(30, Number(task?.maxResults) || 10));
  const searchUrl = buildSerpUrl(engine, task?.query || "");

  const handle = await tabPool.acquireTab(searchUrl);
  let keepOpen = false;
  try {
    const chromeApi = opts.chromeApi || tabPool.chromeApi;
    await waitForTabComplete(chromeApi, handle.tabId, Math.min(15_000, task?.timeoutMs || 15_000));
    await delay(opts.settleMs ?? 900);

    const captured = opts.captureSerp
      ? await opts.captureSerp(handle.tabId, engine, maxResults)
      : await runPageScript(chromeApi, handle.tabId, pageCaptureSerp, [engine, maxResults]);

    const finalUrl = captured?.url || searchUrl;
    const challenge = detectChallengeSignals({
      url: finalUrl,
      title: captured?.title,
      bodyText: captured?.bodyText,
      htmlSnippet: captured?.htmlSnippet,
    });
    if (challenge) {
      keepOpen = true;
      return {
        status: "human_action_required",
        kind: "serp_search",
        finalUrl,
        title: captured?.title || "",
        challenge: { kind: challenge.kind, url: finalUrl, tabId: handle.tabId },
      };
    }

    const hits = [];
    const seen = new Set();
    for (const raw of Array.isArray(captured?.rawHits) ? captured.rawHits : []) {
      if (hits.length >= maxResults) break;
      const url = unwrapSearchRedirectUrl(raw?.href || raw?.url || "");
      if (!isHttpUrl(url) || isInternalSearchEngineUrl(engine, url)) continue;
      if (isSensitiveOrBlockedUrl(url, opts.blockedDomains).hardBlocked) continue;
      if (seen.has(url)) continue;
      const title = cleanInlineText(raw?.title || "");
      if (!title) continue;
      seen.add(url);
      hits.push({ title, url, snippet: cleanInlineText(raw?.snippet || "") });
    }

    const markdown = hits
      .map((h, idx) => `${idx + 1}. [${h.title}](${h.url})${h.snippet ? `\n   ${h.snippet}` : ""}`)
      .join("\n\n");

    return {
      status: "ok",
      kind: "serp_search",
      finalUrl,
      title: captured?.title || "",
      markdown,
      hits,
    };
  } finally {
    await tabPool.releaseTab(handle.tabId, { keepOpen });
  }
}

/**
 * Execute a `page_extract` task with pre- and post-redirect URL security checks.
 */
export async function executePageExtract(tabPool, task, opts = {}) {
  const preGuard = isSensitiveOrBlockedUrl(task?.url || "", opts.blockedDomains);
  if (preGuard.blocked) {
    return {
      status: "blocked",
      kind: "page_extract",
      finalUrl: task?.url || "",
      error: preGuard.reason,
      requiresApproval: preGuard.requiresApproval,
    };
  }

  const handle = await tabPool.acquireTab(task.url);
  let keepOpen = false;
  try {
    const chromeApi = opts.chromeApi || tabPool.chromeApi;
    await waitForTabComplete(chromeApi, handle.tabId, Math.min(20_000, task?.timeoutMs || 20_000));
    await delay(opts.settleMs ?? 1_200);

    // Re-check final URL after redirects before reading DOM.
    let currentUrl = task.url;
    if (chromeApi?.tabs?.get) {
      const tabInfo = await chromeApi.tabs.get(handle.tabId).catch(() => null);
      if (tabInfo?.url) currentUrl = tabInfo.url;
    }
    const postGuard = isSensitiveOrBlockedUrl(currentUrl, opts.blockedDomains);
    if (postGuard.blocked) {
      return {
        status: "blocked",
        kind: "page_extract",
        finalUrl: currentUrl,
        error: postGuard.reason,
        requiresApproval: postGuard.requiresApproval,
      };
    }

    const captured = opts.capturePage
      ? await opts.capturePage(handle.tabId)
      : await runPageScript(chromeApi, handle.tabId, pageExtractReadable, []);

    const finalUrl = captured?.url || currentUrl;
    const finalGuard = isSensitiveOrBlockedUrl(finalUrl, opts.blockedDomains);
    if (finalGuard.blocked) {
      return {
        status: "blocked",
        kind: "page_extract",
        finalUrl,
        error: finalGuard.reason,
        requiresApproval: finalGuard.requiresApproval,
      };
    }

    const challenge = detectChallengeSignals({
      url: finalUrl,
      title: captured?.title,
      bodyText: captured?.bodyText,
      htmlSnippet: captured?.htmlSnippet,
    });
    if (challenge) {
      keepOpen = true;
      return {
        status: "human_action_required",
        kind: "page_extract",
        finalUrl,
        title: captured?.title || "",
        challenge: { kind: challenge.kind, url: finalUrl, tabId: handle.tabId },
      };
    }

    const citations = (Array.isArray(captured?.links) ? captured.links : [])
      .filter((l) => l?.url && !isSensitiveOrBlockedUrl(l.url, opts.blockedDomains).hardBlocked)
      .slice(0, 80)
      .map((l) => ({ title: cleanInlineText(l.title || l.url), url: l.url }));

    return {
      status: "ok",
      kind: "page_extract",
      finalUrl,
      title: captured?.title || "",
      markdown: String(captured?.markdown || ""),
      citations,
    };
  } finally {
    await tabPool.releaseTab(handle.tabId, { keepOpen });
  }
}

/**
 * Execute a `web_ai_query` in a fresh background tab inside `"QioQio Research"`
 * (NEVER touches an active user tab and NEVER injects QioQio tool preamble).
 */
export async function executeWebAiQuery(tabPool, task, opts = {}) {
  const siteId = String(task?.webAiSite || "").trim().toLowerCase();
  if (isForbiddenWebAiSite(siteId)) {
    return {
      status: "blocked",
      kind: "web_ai_query",
      webAiSite: siteId,
      error: "Antigravity is forbidden (QioQio 不支持滥用)",
    };
  }

  if (opts.allowWebAi === false) {
    return {
      status: "blocked",
      kind: "web_ai_query",
      webAiSite: siteId,
      error: "web_ai_query is disabled in extension preferences",
    };
  }

  const allowedSites = Array.isArray(opts.allowedWebAiSites)
    ? opts.allowedWebAiSites.map((s) => String(s).toLowerCase())
    : ALLOWED_WEB_AI_SITES;
  if (!ALLOWED_WEB_AI_SITES.includes(siteId) || !allowedSites.includes(siteId)) {
    return {
      status: "blocked",
      kind: "web_ai_query",
      webAiSite: siteId,
      error: `web AI site '${siteId}' is not allowed`,
    };
  }

  const spec = getSiteSpec(siteId);
  const startUrl = WEB_AI_FRESH_URLS[siteId] || spec?.siteUrl;
  if (!startUrl || isSensitiveOrBlockedUrl(startUrl).blocked) {
    return {
      status: "blocked",
      kind: "web_ai_query",
      webAiSite: siteId,
      error: "invalid or blocked web AI URL",
    };
  }

  const handle = await tabPool.acquireTab(startUrl);
  let keepOpen = false;
  try {
    const chromeApi = opts.chromeApi || tabPool.chromeApi;
    const totalTimeoutMs = Math.max(5_000, Math.min(90_000, Number(task?.timeoutMs) || 45_000));
    const deadline = Date.now() + totalTimeoutMs;

    await waitForTabComplete(chromeApi, handle.tabId, Math.min(15_000, totalTimeoutMs));
    await delay(opts.settleMs ?? 1_000);

    // Step 1: Submit clean query (without QioQio tool-call preamble) after checking for login/CAPTCHA.
    const submitRes = opts.submitWebAi
      ? await opts.submitWebAi(handle.tabId, siteId, task.query)
      : await runPageScript(chromeApi, handle.tabId, pageSubmitWebAiQuery, [siteId, task.query]);

    const preChallenge = detectChallengeSignals(submitRes?.snapshot || {});
    if (preChallenge) {
      keepOpen = true;
      return {
        status: "human_action_required",
        kind: "web_ai_query",
        webAiSite: siteId,
        finalUrl: submitRes?.snapshot?.url || startUrl,
        title: submitRes?.snapshot?.title || "",
        challenge: {
          kind: preChallenge.kind,
          url: submitRes?.snapshot?.url || startUrl,
          tabId: handle.tabId,
        },
      };
    }

    if (!submitRes?.submitted) {
      keepOpen = true;
      return {
        status: "human_action_required",
        kind: "web_ai_query",
        webAiSite: siteId,
        finalUrl: submitRes?.snapshot?.url || startUrl,
        title: submitRes?.snapshot?.title || "",
        challenge: {
          kind: "login_wall",
          url: submitRes?.snapshot?.url || startUrl,
          tabId: handle.tabId,
        },
        error: submitRes?.reason || "web AI composer unavailable (login may be required)",
      };
    }

    // Step 2: Poll for streaming settle (immediately stopping on any challenge/login gate).
    const pollIntervalMs = opts.pollIntervalMs ?? 900;
    let lastText = "";
    let stableTicks = 0;
    let latestHarvest = null;

    while (Date.now() < deadline) {
      await delay(pollIntervalMs);
      const harvest = opts.harvestWebAi
        ? await opts.harvestWebAi(handle.tabId, siteId)
        : await runPageScript(chromeApi, handle.tabId, pageHarvestWebAiResponse, [siteId]);
      latestHarvest = harvest;

      const midChallenge = detectChallengeSignals(harvest || {});
      if (midChallenge) {
        keepOpen = true;
        return {
          status: "human_action_required",
          kind: "web_ai_query",
          webAiSite: siteId,
          finalUrl: harvest?.url || startUrl,
          title: harvest?.title || "",
          challenge: {
            kind: midChallenge.kind,
            url: harvest?.url || startUrl,
            tabId: handle.tabId,
          },
        };
      }

      const answer = String(harvest?.answerText || "").trim();
      if (!harvest?.isGenerating && answer.length > 0) {
        if (answer === lastText) {
          stableTicks += 1;
          if (stableTicks >= 2) break;
        } else {
          lastText = answer;
          stableTicks = 0;
        }
      } else if (answer) {
        lastText = answer;
        stableTicks = 0;
      }
    }

    const answerMarkdown = String(latestHarvest?.answerText || "").trim();
    const citations = (Array.isArray(latestHarvest?.citations) ? latestHarvest.citations : [])
      .filter((c) => c?.url && !isSensitiveOrBlockedUrl(c.url, opts.blockedDomains).hardBlocked)
      .map((c) => ({
        title: cleanInlineText(c.title || c.url),
        url: c.url,
        snippet: cleanInlineText(c.snippet || ""),
      }));

    if (!answerMarkdown) {
      return {
        status: "error",
        kind: "web_ai_query",
        webAiSite: siteId,
        finalUrl: latestHarvest?.url || startUrl,
        title: latestHarvest?.title || "",
        error: "web AI response did not complete before timeout",
      };
    }

    return {
      status: "ok",
      kind: "web_ai_query",
      webAiSite: siteId,
      finalUrl: latestHarvest?.url || startUrl,
      title: latestHarvest?.title || spec?.label || siteId,
      markdown: answerMarkdown,
      citations,
    };
  } finally {
    await tabPool.releaseTab(handle.tabId, { keepOpen });
  }
}

/**
 * Dispatch any claimed research task (`serp_search` | `page_extract` | `web_ai_query`).
 */
export async function executeResearchTask(tabPool, task, opts = {}) {
  const kind = String(task?.kind || "").trim().toLowerCase();
  try {
    if (kind === "serp_search") {
      return await executeSerpSearch(tabPool, task, opts);
    }
    if (kind === "page_extract") {
      return await executePageExtract(tabPool, task, opts);
    }
    if (kind === "web_ai_query") {
      return await executeWebAiQuery(tabPool, task, opts);
    }
    return {
      status: "error",
      kind,
      error: `unsupported research task kind: ${kind}`,
    };
  } catch (err) {
    return {
      status: "error",
      kind,
      error: err?.message || "research task execution failed",
    };
  }
}

/**
 * Strip ASCII control characters (preserving `\n`, `\r`, `\t`) and cap completion
 * payload size cleanly under `MAX_COMPLETE_PAYLOAD_BYTES`.
 */
export function formatResearchCompletionPayload(taskId, result = {}) {
  const cleanStr = (val, maxLen) => {
    if (val === null || val === undefined) return undefined;
    const stripped = String(val)
      .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u200b-\u200d\u202a-\u202e\ufeff]/g, "");
    return maxLen && stripped.length > maxLen ? stripped.slice(0, maxLen) : stripped;
  };

  const validStatuses = new Set(["ok", "human_action_required", "blocked", "error"]);
  const status = validStatuses.has(result.status) ? result.status : "error";

  const payload = {
    taskId: String(taskId || ""),
    status,
    ...(result.finalUrl ? { finalUrl: cleanStr(result.finalUrl, 4_096) } : {}),
    ...(result.title ? { title: cleanStr(result.title, 1_024) } : {}),
    ...(result.markdown !== undefined
      ? { markdown: cleanStr(result.markdown, 3_500_000) }
      : {}),
    hits: Array.isArray(result.hits)
      ? result.hits.slice(0, 50).map((h) => ({
          title: cleanStr(h.title || "", 1_024) || "",
          url: cleanStr(h.url || "", 4_096) || "",
          snippet: cleanStr(h.snippet || "", 4_096) || "",
          ...(h.publishedAt ? { publishedAt: cleanStr(h.publishedAt, 128) } : {}),
        }))
      : [],
    citations: Array.isArray(result.citations)
      ? result.citations.slice(0, 100).map((c) => ({
          title: cleanStr(c.title || "", 1_024) || "",
          url: cleanStr(c.url || "", 4_096) || "",
          ...(c.snippet ? { snippet: cleanStr(c.snippet, 2_048) } : {}),
        }))
      : [],
    ...(result.webAiSite && !isForbiddenWebAiSite(result.webAiSite)
      ? { webAiSite: cleanStr(result.webAiSite, 64) }
      : {}),
    ...(result.challenge
      ? {
          challenge: {
            kind: cleanStr(result.challenge.kind || "challenge", 64) || "challenge",
            url: cleanStr(result.challenge.url || "", 4_096) || "",
            ...(Number.isInteger(result.challenge.tabId) ? { tabId: result.challenge.tabId } : {}),
          },
        }
      : {}),
    ...(result.error ? { error: cleanStr(result.error, 2_048) } : {}),
  };

  // Enforce strict 4 MiB serialized UTF-8 cap.
  const byteLen = (obj) => new TextEncoder().encode(JSON.stringify(obj)).length;
  if (payload.markdown && byteLen(payload) > MAX_COMPLETE_PAYLOAD_BYTES) {
    const excess = byteLen(payload) - MAX_COMPLETE_PAYLOAD_BYTES + 4096;
    payload.markdown = payload.markdown.slice(0, Math.max(0, payload.markdown.length - excess));
  }

  return payload;
}

/**
 * List currently supported (non-Antigravity) site IDs.
 */
export function listSupportedWebAiSiteIds() {
  return SUPPORTED_SITES.map((s) => s.siteId).filter((id) => !isForbiddenWebAiSite(id));
}

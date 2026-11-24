import type { Page } from "@/data/types";

export type CapabilityTab =
  | "overview"
  | "skills"
  | "tools"
  | "mcp"
  | "sources"
  | "conflicts"
  | "policies"
  | "plugins"
  | "activity";

export type RoutingTab = "rules" | "groups" | "intent" | "explain" | "extensions";
export type TrafficTab = "requests" | "usage" | "sessions";
export type ProvidersTab = "providers" | "models" | "subscriptions";
export type NetworkTab = "overview" | "config" | "rules" | "diagnostics";
export type AgentsTab = "agents" | "unknown" | "endpoints" | "bypass";

const VALID_PAGES = new Set<Page>([
  "home",
  "agents",
  "capabilities",
  "traffic",
  "routing",
  "providers",
  "diagnostics",
  "settings",
  "notes",
]);

const HASH_ALIASES: Record<string, Page> = {
  overview: "home",
  requests: "traffic",
  network: "diagnostics",
};

const VALID_TABS: Partial<Record<Page, readonly string[]>> = {
  agents: ["agents", "unknown", "endpoints", "bypass"],
  capabilities: [
    "overview",
    "skills",
    "tools",
    "mcp",
    "sources",
    "conflicts",
    "policies",
    "plugins",
    "activity",
  ],
  traffic: ["requests", "usage", "sessions"],
  routing: ["rules", "groups", "intent", "explain", "extensions"],
  providers: ["providers", "models", "subscriptions"],
  diagnostics: ["overview", "config", "rules", "diagnostics"],
};

const CAPABILITY_TAB_ALIASES: Record<string, CapabilityTab> = {
  extensions: "plugins",
};

export type ParsedHash = {
  page: Page;
  subTab?: string;
};

export function parseAppHash(rawHash: string): ParsedHash | null {
  const cleaned = rawHash.replace(/^#\/?/, "").trim();
  if (!cleaned) return null;
  const [rawPage, rawSub] = cleaned.split("/", 2);
  const mappedPage = (HASH_ALIASES[rawPage] ?? rawPage) as Page;
  if (!VALID_PAGES.has(mappedPage)) return null;

  const allowedTabs = VALID_TABS[mappedPage];
  if (!allowedTabs) {
    return { page: mappedPage };
  }
  const normalizedSub =
    mappedPage === "capabilities" && rawSub
      ? (CAPABILITY_TAB_ALIASES[rawSub] ?? rawSub)
      : rawSub;
  if (normalizedSub && allowedTabs.includes(normalizedSub)) {
    return { page: mappedPage, subTab: normalizedSub };
  }
  return { page: mappedPage, subTab: allowedTabs[0] };
}

export function buildAppHash(page: Page, subTab?: string): string {
  const allowedTabs = VALID_TABS[page];
  if (!allowedTabs || !subTab || subTab === allowedTabs[0] || !allowedTabs.includes(subTab)) {
    return `#${page}`;
  }
  return `#${page}/${subTab}`;
}

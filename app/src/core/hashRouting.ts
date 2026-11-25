import type { Page } from "@/data/types";

export type CapabilityTab =
  | "skills"
  | "tools"
  | "mcp"
  | "plugins"
  | "activity"
  | "sources"
  | "conflicts"
  | "policies";

export type RoutingTab = "rules" | "groups" | "advanced";
export type RoutingAdvancedTab = "test" | "intent" | "extensions";
export type TrafficTab = "requests" | "usage" | "sessions";
export type ProvidersTab = "providers" | "models" | "subscriptions";
export type NetworkTab = "access" | "rules" | "diagnostics" | "advanced";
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
    "skills",
    "tools",
    "mcp",
    "plugins",
    "activity",
    "sources",
    "conflicts",
    "policies",
  ],
  traffic: ["requests", "usage", "sessions"],
  routing: ["rules", "groups", "advanced"],
  providers: ["providers", "models", "subscriptions"],
  diagnostics: ["access", "rules", "diagnostics", "advanced"],
};

const CAPABILITY_TAB_ALIASES: Record<string, CapabilityTab> = {
  overview: "skills",
  extensions: "plugins",
};

const ROUTING_TAB_ALIASES: Record<string, RoutingTab> = {
  intent: "advanced",
  explain: "advanced",
  extensions: "advanced",
};

const NETWORK_TAB_ALIASES: Record<string, NetworkTab> = {
  overview: "access",
  config: "access",
};

export function routingAdvancedSubTabForAlias(rawSub?: string): RoutingAdvancedTab | null {
  if (rawSub === "intent") return "intent";
  if (rawSub === "extensions") return "extensions";
  if (rawSub === "explain" || rawSub === "test") return "test";
  return null;
}

export type ParsedHash = {
  page: Page;
  subTab?: string;
  routingAdvancedTab?: RoutingAdvancedTab;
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
  let normalizedSub = rawSub;
  if (mappedPage === "capabilities" && rawSub) {
    normalizedSub = CAPABILITY_TAB_ALIASES[rawSub] ?? rawSub;
  } else if (mappedPage === "routing" && rawSub) {
    normalizedSub = ROUTING_TAB_ALIASES[rawSub] ?? rawSub;
  } else if (mappedPage === "diagnostics" && rawSub) {
    normalizedSub = NETWORK_TAB_ALIASES[rawSub] ?? rawSub;
  }
  const routingAdvancedTab =
    mappedPage === "routing" ? (routingAdvancedSubTabForAlias(rawSub) ?? undefined) : undefined;
  if (normalizedSub && allowedTabs.includes(normalizedSub)) {
    return { page: mappedPage, subTab: normalizedSub, ...(routingAdvancedTab ? { routingAdvancedTab } : {}) };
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

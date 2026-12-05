import type { Model, Provider } from "@/data/types";

export interface ModelFilterQuery {
  search: string;
  providerId: string;
  onlyEnabled: boolean;
}

export function filterModels(
  models: Model[],
  providers: Provider[],
  query: ModelFilterQuery,
): Model[] {
  const q = query.search.trim().toLowerCase();
  const providerNameById = new Map(providers.map((p) => [p.id, p.name.toLowerCase()]));

  return models.filter((m) => {
    if (query.onlyEnabled && !m.enabled) return false;
    if (query.providerId !== "all" && !m.providers.includes(query.providerId)) return false;
    if (q) {
      const provText = m.providers
        .map((id) => `${id} ${providerNameById.get(id) ?? ""}`)
        .join(" ")
        .toLowerCase();
      const hay = `${m.id} ${m.label} ${m.alias ?? ""} ${provText}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
}

export interface PageSlice<T> {
  items: T[];
  page: number;
  totalPages: number;
  totalItems: number;
  startIndex: number;
  endIndex: number;
}

export function paginateItems<T>(
  items: T[],
  requestedPage: number,
  pageSize: number,
): PageSlice<T> {
  const safeSize = Math.max(1, pageSize);
  const totalItems = items.length;
  const totalPages = Math.max(1, Math.ceil(totalItems / safeSize));
  const page = Math.min(Math.max(1, requestedPage), totalPages);
  const startOffset = (page - 1) * safeSize;
  const sliced = items.slice(startOffset, startOffset + safeSize);

  return {
    items: sliced,
    page,
    totalPages,
    totalItems,
    startIndex: totalItems === 0 ? 0 : startOffset + 1,
    endIndex: totalItems === 0 ? 0 : startOffset + sliced.length,
  };
}

/** 格式化价格；仅当真实价格 > 0 且存在时输出，否则如实显示 Unknown。 */
export function formatProviderPrice(price?: [number, number]): string {
  if (!price || (price[0] <= 0 && price[1] <= 0)) return "Unknown";
  return `$${price[0]} / $${price[1]} per 1M`;
}

export function formatContextLabel(context?: string | null): string {
  const trimmed = (context ?? "").trim();
  return trimmed || "Unknown";
}

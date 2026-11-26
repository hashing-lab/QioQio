import type { ObservedSiteCandidate } from "@/lib/api/schema";
import type { UnknownProcess } from "@/data/types";

/** 过滤掉已注册、已忽略或所属域名已关联到现有 Web Agent 的观察站点。 */
export function filterPendingObservedSites(
  sites: ObservedSiteCandidate[],
  registeredWebHosts: ReadonlySet<string>,
): ObservedSiteCandidate[] {
  return sites.filter(
    (site) =>
      !site.ignored &&
      !site.alreadyRegistered &&
      !registeredWebHosts.has(site.canonicalHost.toLowerCase()) &&
      !registeredWebHosts.has(site.host.toLowerCase()),
  );
}

/** 计算待处理的新发现应用或站点总数（均排除已忽略项）。 */
export function countPendingDiscoveries(
  pendingSites: ObservedSiteCandidate[],
  unknown: Pick<UnknownProcess, "ignored">[],
): number {
  return pendingSites.length + unknown.filter((u) => !u.ignored).length;
}

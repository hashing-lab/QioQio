import type { RequestLog } from "@/data/types";

/** 判断请求是否属于透传/隧道流量。 */
export function isPassthroughRequest(
  r: Pick<RequestLog, "action" | "status" | "protocol" | "method">,
): boolean {
  return (
    r.action === "passthrough" ||
    r.status === "tunnel" ||
    r.protocol?.toLowerCase() === "tunnel" ||
    r.method?.trim().toUpperCase() === "CONNECT"
  );
}

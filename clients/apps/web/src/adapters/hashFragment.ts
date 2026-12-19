export interface ScannedPairingParams {
  mode: "relay" | "direct" | null;
  hostId: string;
  pairId: string;
  bootstrapSecretHex: string;
  baseUrl: string;
}

export interface LocationLike {
  origin: string;
  pathname: string;
  search: string;
  hash: string;
}

export interface HistoryLike {
  replaceState(data: unknown, unused: string, url?: string | URL | null): void;
}

export function parseAndScrubPairingUrl(
  loc: LocationLike = window.location,
  hist: HistoryLike = window.history
): ScannedPairingParams {
  const result: ScannedPairingParams = {
    mode: null,
    hostId: "",
    pairId: "",
    bootstrapSecretHex: "",
    baseUrl: loc.origin,
  };

  const rawHash = loc.hash.startsWith("#") ? loc.hash.slice(1) : loc.hash;
  let scrubbed = false;

  if (rawHash) {
    const hashParams = new URLSearchParams(rawHash);
    const v = hashParams.get("v");
    const h = hashParams.get("h") ?? hashParams.get("host") ?? "";
    const p = hashParams.get("p") ?? hashParams.get("pair") ?? "";
    const bs = hashParams.get("bs") ?? hashParams.get("bootstrap_secret") ?? "";

    if (v === "2" || h || p || bs) {
      result.mode = h || bs ? "relay" : p ? "direct" : null;
      result.hostId = h.trim();
      result.pairId = p.trim();
      result.bootstrapSecretHex = bs.trim();
    }
    scrubbed = true;
  }

  const searchParams = new URLSearchParams(loc.search);
  const qPair = searchParams.get("pair");
  const qHost = searchParams.get("host");
  if (qPair && !result.pairId) {
    result.pairId = qPair.trim();
    if (!result.mode) result.mode = "direct";
    searchParams.delete("pair");
    scrubbed = true;
  }
  if (qHost && !result.hostId) {
    result.hostId = qHost.trim();
    searchParams.delete("host");
    scrubbed = true;
  }

  if (scrubbed) {
    const remainingSearch = searchParams.toString();
    const cleanUrl = `${loc.pathname}${remainingSearch ? `?${remainingSearch}` : ""}`;
    try {
      hist.replaceState(null, "", cleanUrl);
    } catch {
      // Ignore history API errors in restricted environments.
    }
  }

  return result;
}

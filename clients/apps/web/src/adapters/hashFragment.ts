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

/**
 * Parses a pasted pairing link (`https://.../#v=2&...`, `http://.../#p=...`, `/?pair=...`),
 * raw `#fragment`, 6-digit numeric short code (`482 910`), or legacy `pair-...` ID.
 */
export function parsePairingInput(raw: string, fallbackOrigin: string): ScannedPairingParams | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  // 1. Full URL (`http://...` or `https://...`)
  if (/^https?:\/\//i.test(trimmed)) {
    try {
      const u = new URL(trimmed);
      const parsed = extractParamsFromParts(u.origin, u.search, u.hash);
      if (parsed.pairId) return parsed;
    } catch {
      return null;
    }
  }

  // 2. Raw hash fragment (`#v=2&...` or `v=2&...` or `#p=...`)
  if (trimmed.startsWith("#") || trimmed.includes("bs=") || trimmed.includes("p=")) {
    const asHash = trimmed.startsWith("#") ? trimmed : `#${trimmed}`;
    const parsed = extractParamsFromParts(fallbackOrigin, "", asHash);
    if (parsed.pairId) return parsed;
  }

  // 3. 6-digit numeric short code (spaces / hyphens allowed)
  const digits = trimmed.replace(/[\s-]+/g, "");
  if (/^\d{6}$/.test(digits)) {
    return {
      mode: "direct",
      hostId: "",
      pairId: digits,
      bootstrapSecretHex: "",
      baseUrl: fallbackOrigin,
    };
  }

  // 4. Legacy `pair-...` ID
  if (/^pair-[a-zA-Z0-9_-]{4,}$/.test(trimmed)) {
    return {
      mode: "direct",
      hostId: "",
      pairId: trimmed,
      bootstrapSecretHex: "",
      baseUrl: fallbackOrigin,
    };
  }

  return null;
}

function extractParamsFromParts(origin: string, search: string, hash: string): ScannedPairingParams {
  const result: ScannedPairingParams = {
    mode: null,
    hostId: "",
    pairId: "",
    bootstrapSecretHex: "",
    baseUrl: origin,
  };

  const rawHash = hash.startsWith("#") ? hash.slice(1) : hash;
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
  }

  const searchParams = new URLSearchParams(search);
  const qPair = searchParams.get("pair");
  const qHost = searchParams.get("host");
  if (qPair && !result.pairId) {
    result.pairId = qPair.trim();
    if (!result.mode) result.mode = "direct";
  }
  if (qHost && !result.hostId) {
    result.hostId = qHost.trim();
  }
  return result;
}

export function parseAndScrubPairingUrl(
  loc: LocationLike = window.location,
  hist: HistoryLike = window.history
): ScannedPairingParams {
  const result = extractParamsFromParts(loc.origin, loc.search, loc.hash);

  const searchParams = new URLSearchParams(loc.search);
  const hadQueryPair = searchParams.has("pair") || searchParams.has("host");
  if (searchParams.has("pair")) searchParams.delete("pair");
  if (searchParams.has("host")) searchParams.delete("host");

  const scrubbed = Boolean(loc.hash && loc.hash !== "#") || hadQueryPair;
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

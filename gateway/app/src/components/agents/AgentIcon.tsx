import * as React from "react";
import type { Agent } from "@/data/types";
import { resolveLobeBrandKey } from "@/core/brandResolver";
import { LobeBrandBadge } from "@/components/ui/BrandIcons";
import { cn } from "@/lib/cn";
import qioLogoUrl from "@/assets/qioqio-logo.png";

/**
 * Evocative, original app-tile artwork (not trademark logos). The production app reads real
 * .app icons via NSWorkspace and falls back to a unified terminal tile for CLI tools.
 */
type Art = { bg: [string, string]; glyph: React.ReactNode; dark?: boolean };

const ray = (n: number, r1: number, r2: number) =>
  Array.from({ length: n }, (_, i) => {
    const a = (i / n) * Math.PI * 2 - Math.PI / 2;
    return (
      <line
        key={i}
        x1={32 + Math.cos(a) * r1}
        y1={32 + Math.sin(a) * r1}
        x2={32 + Math.cos(a) * r2}
        y2={32 + Math.sin(a) * r2}
      />
    );
  });

const terminal = (letter: string, color: string): Art => ({
  bg: ["#2c2c30", "#121214"],
  dark: true,
  glyph: (
    <g>
      <rect x="9" y="11" width="46" height="5" rx="2.5" fill="#ffffff" opacity="0.08" />
      <circle cx="13" cy="13.5" r="1.3" fill="#ff5f57" />
      <circle cx="17.5" cy="13.5" r="1.3" fill="#febc2e" />
      <circle cx="22" cy="13.5" r="1.3" fill="#28c840" />
      <path
        d="M15 28 l7 5 -7 5"
        fill="none"
        stroke="#e8e8ea"
        strokeWidth="3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <line
        x1="25"
        y1="40"
        x2="34"
        y2="40"
        stroke="#e8e8ea"
        strokeWidth="3"
        strokeLinecap="round"
      />
      <text
        x="50"
        y="52"
        textAnchor="end"
        fontSize="15"
        fontWeight="700"
        fill={color}
        fontFamily="ui-monospace, SF Mono, Menlo, monospace"
      >
        {letter}
      </text>
    </g>
  ),
});

const ART: Record<string, Art> = {
  "claude-code": {
    bg: ["#e48a5f", "#c15f3c"],
    glyph: (
      <g stroke="#fff7f0" strokeWidth="4.2" strokeLinecap="round">
        {ray(10, 5, 19)}
      </g>
    ),
  },
  codex: {
    bg: ["#3a3a3e", "#0c0c0e"],
    dark: true,
    glyph: (
      <g fill="none" stroke="#f4f4f6" strokeWidth="3.4">
        <ellipse cx="32" cy="32" rx="17" ry="7.5" />
        <ellipse cx="32" cy="32" rx="17" ry="7.5" transform="rotate(60 32 32)" />
        <ellipse cx="32" cy="32" rx="17" ry="7.5" transform="rotate(120 32 32)" />
      </g>
    ),
  },
  cursor: {
    bg: ["#3b3b40", "#151518"],
    dark: true,
    glyph: (
      <g strokeLinejoin="round">
        <path d="M32 13 L49 22.5 L32 32 L15 22.5 Z" fill="#f2f2f4" />
        <path d="M15 22.5 L32 32 L32 51 L15 41.5 Z" fill="#8d8d94" />
        <path d="M49 22.5 L32 32 L32 51 L49 41.5 Z" fill="#55555b" />
        <path d="M32 32 L49 22.5" stroke="#151518" strokeWidth="1.2" />
      </g>
    ),
  },
  "gemini-cli": {
    bg: ["#1d2040", "#0a0b1a"],
    dark: true,
    glyph: (
      <g>
        <defs>
          <linearGradient id="gem" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0" stopColor="#5aa8ff" />
            <stop offset="0.55" stopColor="#9b72f2" />
            <stop offset="1" stopColor="#f0719a" />
          </linearGradient>
        </defs>
        <path
          d="M32 11 C33.6 23 41 30.4 53 32 C41 33.6 33.6 41 32 53 C30.4 41 23 33.6 11 32 C23 30.4 30.4 23 32 11 Z"
          fill="url(#gem)"
        />
      </g>
    ),
  },
  zed: {
    bg: ["#2f6df0", "#0d45c4"],
    glyph: (
      <g
        fill="none"
        stroke="#ffffff"
        strokeWidth="4.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d="M19 20 H45 L19 44 H45" />
        <path d="M40 15 L47 15" opacity="0.6" />
      </g>
    ),
  },
  windsurf: {
    bg: ["#18b3a3", "#0a6577"],
    glyph: (
      <g fill="none" stroke="#f2fffd" strokeWidth="3.6" strokeLinecap="round">
        <path d="M13 25 c6 -6 12 6 19 0 s13 -6 19 0" />
        <path d="M13 34 c6 -6 12 6 19 0 s13 -6 19 0" opacity="0.85" />
        <path d="M13 43 c6 -6 12 6 19 0 s13 -6 19 0" opacity="0.6" />
      </g>
    ),
  },
  opencode: terminal("OC", "#7ee0a1"),
  pi: terminal("PI", "#38bdf8"),
  aider: terminal("A", "#4ade80"),
  crush: terminal("C", "#f472b6"),
  "deepseek-web": {
    bg: ["#4f6ef7", "#2e46c7"],
    glyph: (
      <g fill="none" stroke="#ffffff" strokeWidth="3.6" strokeLinecap="round" strokeLinejoin="round">
        <circle cx="32" cy="32" r="17" opacity="0.28" />
        <path d="M21 26 C26 18 39 18 44 27 C46 32 42 44 31 44 C22 44 19 36 22 30" />
        <circle cx="35" cy="30" r="2.6" fill="#fff" stroke="none" />
      </g>
    ),
  },
  "doubao-web": {
    bg: ["#2bb673", "#12804c"],
    glyph: (
      <g fill="none" stroke="#ffffff" strokeWidth="3.4">
        <circle cx="32" cy="32" r="16" />
        <path d="M24 31 c3 -5 13 -5 16 0" strokeLinecap="round" />
        <circle cx="26" cy="28" r="2" fill="#fff" stroke="none" />
        <circle cx="38" cy="28" r="2" fill="#fff" stroke="none" />
      </g>
    ),
  },
};

const webTile = (letter: string, bg: [string, string]): Art => ({
  bg,
  glyph: (
    <g>
      <circle cx="32" cy="32" r="18" fill="none" stroke="#ffffff" strokeOpacity="0.28" strokeWidth="2.5" />
      <ellipse cx="32" cy="32" rx="9" ry="18" fill="none" stroke="#ffffff" strokeOpacity="0.22" strokeWidth="2" />
      <line x1="14" y1="32" x2="50" y2="32" stroke="#ffffff" strokeOpacity="0.22" strokeWidth="2" />
      <text
        x="32"
        y="40"
        textAnchor="middle"
        fontSize="22"
        fontWeight="700"
        fill="#fff"
        fontFamily="-apple-system, system-ui"
      >
        {letter}
      </text>
    </g>
  ),
});

function resolveAgentArt(agent: Pick<Agent, "id" | "name" | "kind" | "siteAdapterId">): Art | undefined {
  if (ART[agent.id]) return ART[agent.id];
  const lower = `${agent.id} ${agent.name} ${agent.siteAdapterId ?? ""}`.toLowerCase();
  if (lower.includes("deepseek")) return ART["deepseek-web"];
  if (lower.includes("doubao") || lower.includes("豆包")) return ART["doubao-web"];
  if (lower.includes("claude")) return ART["claude-code"];
  if (lower.includes("codex") || lower.includes("chatgpt")) return ART["codex"];
  if (lower.includes("cursor")) return ART["cursor"];
  if (lower.includes("gemini")) return ART["gemini-cli"];
  if (lower.includes("zed")) return ART["zed"];
  if (lower.includes("windsurf")) return ART["windsurf"];
  if (lower.includes("opencode")) return ART["opencode"];
  if (/\bpi\b/.test(lower) || lower.includes("pi cli")) return ART["pi"];
  if (lower.includes("aider")) return ART["aider"];
  if (lower.includes("crush")) return ART["crush"];
  if (lower.includes("kimi")) return webTile("K", ["#18181b", "#3f3f46"]);
  if (lower.includes("qwen") || lower.includes("通义") || lower.includes("千问")) return webTile("Q", ["#6366f1", "#4338ca"]);
  if (lower.includes("yuanbao") || lower.includes("元宝")) return webTile("元", ["#0ea5e9", "#0369a1"]);
  if (lower.includes("perplexity")) return webTile("P", ["#14b8a6", "#0f766e"]);
  if (lower.includes("grok")) return webTile("G", ["#27272a", "#09090b"]);
  if (agent.kind === "web") return webTile(agent.name.slice(0, 1).toUpperCase() || "W", ["#3b82f6", "#1d4ed8"]);
  return undefined;
}

export type AgentIconInput = Pick<Agent, "id" | "name" | "kind" | "siteAdapterId"> &
  Partial<Pick<Agent, "siteUrl" | "siteDomains" | "faviconUrl" | "endpoint">>;

export function AgentIcon({
  agent,
  size = 52,
  className,
}: {
  agent: AgentIconInput;
  size?: number;
  className?: string;
}) {
  const uid = React.useId().replace(/:/g, "");
  const [faviconError, setFaviconError] = React.useState(false);

  React.useEffect(() => {
    setFaviconError(false);
  }, [agent.faviconUrl]);

  if (agent.kind === "unknown")
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 64 64"
        className={cn("shrink-0", className)}
        aria-hidden
      >
        <rect
          x="3"
          y="3"
          width="58"
          height="58"
          rx="14"
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.35"
          strokeWidth="2"
          strokeDasharray="5 4"
        />
        <text
          x="32"
          y="42"
          textAnchor="middle"
          fontSize="27"
          fontWeight="600"
          fill="currentColor"
          fillOpacity="0.55"
          fontFamily="-apple-system, system-ui"
        >
          ?
        </text>
      </svg>
    );

  // 1. Prefer official @lobehub/icons logo whenever client, model brand, or Web domain matches
  const lobeKey = resolveLobeBrandKey({
    brand: agent.id,
    name: agent.name,
    domainHint:
      agent.siteDomains?.[0] ?? agent.siteUrl ?? agent.siteAdapterId ?? agent.endpoint,
  });
  if (lobeKey) {
    return <LobeBrandBadge brandKey={lobeKey} sizePx={size} className={className} />;
  }

  // 2. Unrecognized custom Web agents fall back to site favicon when available
  if (agent.faviconUrl && !faviconError) {
    const radiusClass =
      size <= 18 ? "rounded" : size <= 28 ? "rounded-md" : "rounded-xl";
    return (
      <span
        style={{ width: size, height: size }}
        className={cn(
          "inline-flex shrink-0 items-center justify-center overflow-hidden border border-[var(--qq-control-border)] bg-[var(--qq-control-solid)] select-none dark:border-white/[0.12] dark:bg-[#1C2028]",
          radiusClass,
          className,
        )}
        aria-hidden="true"
        title={agent.siteDomains?.[0] || agent.name}
      >
        <img
          src={agent.faviconUrl}
          alt={agent.name}
          referrerPolicy="no-referrer"
          onError={() => setFaviconError(true)}
          className="h-full w-full object-contain p-0.5"
        />
      </span>
    );
  }

  const art: Art =
    resolveAgentArt(agent) ??
    (agent.kind === "cli" || agent.kind === "custom"
      ? terminal(agent.name.slice(0, 1).toUpperCase(), "#93c5fd")
      : {
          bg: ["#8e8e96", "#5d5d66"],
          glyph: (
            <text
              x="32"
              y="42"
              textAnchor="middle"
              fontSize="26"
              fontWeight="700"
              fill="#fff"
              fontFamily="-apple-system, system-ui"
            >
              {agent.name.slice(0, 1).toUpperCase()}
            </text>
          ),
        });
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      className={cn("shrink-0 drop-shadow-[0_1px_1.5px_rgba(0,0,0,0.22)]", className)}
      aria-hidden
    >
      <defs>
        <linearGradient id={`bg${uid}`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor={art.bg[0]} />
          <stop offset="1" stopColor={art.bg[1]} />
        </linearGradient>
        <linearGradient id={`hl${uid}`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#fff" stopOpacity={art.dark ? 0.16 : 0.28} />
          <stop offset="0.5" stopColor="#fff" stopOpacity="0" />
        </linearGradient>
      </defs>
      <rect x="3" y="3" width="58" height="58" rx="14" fill={`url(#bg${uid})`} />
      {art.glyph}
      <rect x="3" y="3" width="58" height="58" rx="14" fill={`url(#hl${uid})`} />
      <rect
        x="3.5"
        y="3.5"
        width="57"
        height="57"
        rx="13.5"
        fill="none"
        stroke={art.dark ? "#fff" : "#000"}
        strokeOpacity={art.dark ? 0.12 : 0.1}
      />
    </svg>
  );
}

const MENUBAR_SVG_PATH =
  "M 160.500 383.755 C 157.234 383.610 147.323 382.678 145.167 382.313 C 133.150 380.280 126.509 378.582 117.167 375.156 C 114.783 374.282 112.308 373.376 111.667 373.143 C 108.960 372.162 104.598 370.160 100.685 368.105 C 91.849 363.463 89.946 362.372 86.851 360.173 C 85.741 359.385 83.183 357.737 81.167 356.510 C 67.768 348.362 46.511 326.854 37.007 311.833 C 27.545 296.877 24.119 290.235 19.811 278.500 C 19.138 276.667 18.147 273.967 17.608 272.500 C 14.725 264.649 12.497 256.798 11.317 250.333 C 11.133 249.325 10.776 247.525 10.523 246.333 C 7.262 230.966 6.738 202.161 9.480 189.007 C 9.729 187.812 10.181 185.558 10.485 184.000 C 12.850 171.854 14.840 165.071 19.451 153.450 C 21.070 149.367 23.512 143.752 24.284 142.333 C 26.079 139.037 27.516 136.339 28.740 133.970 C 29.554 132.396 31.046 129.846 32.056 128.304 C 35.173 123.545 38.952 117.872 39.554 117.049 C 40.084 116.324 40.097 115.756 39.724 109.549 C 39.237 101.429 39.211 91.096 39.668 86.333 C 39.852 84.408 40.147 81.258 40.323 79.333 C 42.309 57.653 49.335 36.173 58.585 23.500 C 62.687 17.881 69.228 12.783 74.047 11.451 C 77.195 10.580 84.151 10.648 88.414 11.592 C 97.453 13.591 110.673 21.078 121.000 30.046 C 122.558 31.399 125.108 33.542 126.667 34.807 C 129.504 37.111 136.655 44.334 140.687 48.967 C 143.415 52.102 143.614 52.224 145.221 51.745 C 145.924 51.535 148.225 50.842 150.333 50.204 C 166.145 45.421 181.070 43.386 197.500 43.771 C 207.345 44.003 211.632 44.531 223.904 47.023 C 225.767 47.402 229.293 48.290 230.333 48.642 C 230.792 48.798 232.067 49.168 233.167 49.465 C 234.821 49.911 238.994 51.098 241.798 51.918 C 242.279 52.059 243.115 51.360 245.298 48.989 C 251.339 42.431 256.948 36.825 259.833 34.463 C 261.483 33.112 264.399 30.730 266.312 29.169 C 276.916 20.517 285.278 15.644 295.667 12.062 C 299.092 10.882 299.277 10.856 304.333 10.845 C 311.161 10.830 314.304 11.841 319.660 15.778 C 329.216 22.801 338.073 43.169 341.499 66.000 C 341.788 67.925 342.164 70.325 342.334 71.333 C 343.501 78.237 343.925 100.205 343.102 111.110 C 342.847 114.480 342.817 116.647 343.017 117.110 C 343.412 118.017 343.538 118.218 347.083 123.568 C 348.688 125.989 350.000 128.049 350.000 128.146 C 350.000 128.242 350.607 129.313 351.348 130.524 C 356.815 139.455 364.245 157.560 367.138 169.000 C 367.254 169.458 367.726 171.333 368.186 173.167 C 368.647 175.000 369.233 177.325 369.489 178.333 C 373.142 192.719 374.886 213.888 373.544 227.539 C 373.239 230.634 372.831 234.817 372.636 236.833 C 372.442 238.850 372.064 241.550 371.797 242.833 C 371.529 244.117 370.937 247.117 370.481 249.500 C 369.511 254.571 369.230 255.755 367.996 260.000 C 367.489 261.742 366.585 264.967 365.987 267.167 C 365.389 269.367 363.942 273.642 362.771 276.667 C 361.600 279.692 360.475 282.617 360.271 283.167 C 359.463 285.342 357.941 288.468 354.542 294.936 C 349.645 304.254 348.579 305.934 341.833 314.975 C 339.479 318.131 336.907 320.991 336.419 320.996 C 335.949 321.001 329.327 315.977 325.890 313.008 C 324.638 311.927 321.742 309.882 319.455 308.466 C 315.799 306.201 309.598 302.005 308.419 300.999 C 308.101 300.727 308.377 300.167 309.618 298.573 C 311.406 296.274 314.585 291.602 314.875 290.845 C 315.149 290.131 312.554 287.222 309.842 285.204 C 299.183 277.274 286.027 272.315 270.560 270.396 C 267.036 269.959 266.265 269.269 266.402 266.683 C 266.568 263.565 267.693 263.162 276.167 263.185 C 284.742 263.209 290.231 264.322 302.454 268.519 C 307.256 270.168 317.831 276.179 320.730 278.909 C 321.223 279.373 321.831 279.675 322.081 279.579 C 323.407 279.070 330.580 262.661 331.893 257.132 C 332.207 255.809 327.228 253.666 320.439 252.202 C 311.173 250.205 305.364 249.635 294.382 249.644 C 285.651 249.651 283.913 249.804 275.104 251.334 C 270.146 252.195 269.228 252.059 267.954 250.269 C 266.475 248.191 268.207 245.989 272.333 244.700 C 291.010 238.866 312.585 238.678 331.667 244.183 C 334.660 245.046 335.313 245.122 335.450 244.621 C 336.518 240.735 337.253 236.511 338.224 228.667 C 338.984 222.532 339.095 201.718 338.394 196.667 C 337.059 187.037 335.931 181.664 333.496 173.333 C 331.678 167.114 330.898 164.897 329.329 161.500 C 329.160 161.133 328.398 159.258 327.637 157.333 C 325.810 152.713 324.187 149.498 321.798 145.763 C 320.717 144.075 318.640 140.793 317.181 138.471 C 315.722 136.149 313.653 133.030 312.584 131.541 C 311.060 129.420 310.680 128.653 310.830 128.000 C 311.030 127.132 311.852 122.125 312.964 115.000 C 315.474 98.923 315.475 85.699 312.966 68.167 C 312.107 62.166 311.311 58.551 310.046 54.905 C 305.575 42.027 300.109 41.720 284.515 53.470 C 280.609 56.412 267.716 69.234 264.542 73.331 C 263.052 75.255 260.272 78.780 258.364 81.164 C 256.456 83.549 253.500 87.625 251.795 90.222 C 248.111 95.832 248.362 95.636 246.303 94.516 C 244.300 93.425 235.697 90.200 232.500 89.340 C 231.217 88.995 228.592 88.267 226.667 87.722 C 224.742 87.178 222.267 86.552 221.167 86.333 C 220.067 86.113 218.348 85.723 217.347 85.466 C 213.565 84.497 213.352 85.136 216.677 87.471 C 223.260 92.094 230.699 103.520 232.333 111.520 C 234.241 120.864 233.974 125.832 231.104 134.333 C 229.388 139.417 228.935 139.672 227.295 136.474 C 225.519 133.012 219.591 125.492 214.285 119.971 C 211.538 117.112 205.800 113.548 199.238 110.624 C 194.955 108.716 194.158 108.591 194.482 109.881 C 195.232 112.868 196.335 119.927 196.528 122.969 C 197.255 134.468 192.117 150.368 184.291 160.833 C 179.574 167.142 167.166 179.000 165.282 179.000 C 165.025 179.000 163.994 178.377 162.991 177.616 C 152.476 169.637 131.782 167.101 116.500 171.919 C 111.453 173.510 110.180 174.400 109.233 177.000 C 106.980 183.187 107.087 192.671 109.539 204.036 C 109.803 205.261 109.304 205.330 105.833 204.550 C 96.241 202.395 79.938 204.336 71.667 208.619 C 70.292 209.331 67.844 210.599 66.228 211.436 C 60.665 214.319 54.574 219.587 49.582 225.833 C 45.895 230.447 45.594 231.137 46.002 234.038 C 46.514 237.684 47.533 242.731 48.518 246.500 C 48.996 248.333 49.471 250.183 49.572 250.611 C 49.838 251.741 50.487 251.833 51.734 250.920 C 52.338 250.477 55.083 249.180 57.833 248.038 C 60.583 246.896 63.060 245.841 63.338 245.694 C 64.663 244.991 73.263 242.736 78.667 241.675 C 89.145 239.618 104.631 239.698 115.324 241.865 C 121.117 243.039 128.085 245.270 129.087 246.272 C 131.324 248.509 129.460 251.451 125.856 251.373 C 124.608 251.346 123.483 251.259 123.357 251.181 C 123.230 251.103 121.335 250.815 119.146 250.543 C 101.145 248.301 83.848 249.886 70.333 255.017 C 69.325 255.400 67.975 255.911 67.333 256.153 C 66.692 256.396 64.667 257.296 62.833 258.153 C 61.000 259.011 58.322 260.179 56.883 260.750 C 53.858 261.949 53.721 262.151 54.494 264.263 C 57.079 271.323 58.198 273.682 61.914 279.908 C 65.591 286.068 65.118 285.829 68.052 283.007 C 70.286 280.857 75.310 277.220 77.865 275.902 C 78.432 275.609 80.832 274.215 83.198 272.804 C 95.576 265.423 116.066 261.081 126.120 263.709 C 131.234 265.046 129.405 270.657 123.853 270.665 C 122.528 270.667 121.709 270.794 115.302 271.992 C 107.384 273.473 97.591 276.868 92.119 280.028 C 85.612 283.785 72.667 293.685 72.667 294.904 C 72.667 296.672 86.123 310.976 92.347 315.825 C 103.691 324.661 118.263 332.611 129.333 336.002 C 131.258 336.592 133.433 337.268 134.167 337.504 C 141.986 340.024 155.375 341.802 164.789 341.570 C 175.155 341.315 179.073 340.777 187.185 338.498 C 193.952 336.597 196.004 335.834 202.716 332.729 C 209.508 329.587 210.730 328.928 215.333 325.921 C 218.360 323.944 229.980 317.447 234.667 315.111 C 253.743 305.602 278.751 304.565 297.194 312.518 C 306.255 316.426 310.654 319.152 321.833 327.785 C 341.750 343.166 351.323 347.172 365.274 345.961 C 371.931 345.382 380.117 342.669 383.933 339.775 C 385.118 338.876 386.159 338.951 385.871 339.915 C 385.774 340.237 385.525 341.550 385.317 342.833 C 382.828 358.158 367.751 374.225 350.117 380.345 C 330.172 387.267 311.101 383.616 287.317 368.323 C 281.836 364.798 275.570 361.819 270.871 360.504 C 264.560 358.738 253.137 358.632 248.939 360.301 C 248.514 360.470 247.267 360.938 246.167 361.342 C 241.879 362.916 239.205 364.089 234.599 366.415 C 208.969 379.361 193.992 383.306 168.833 383.735 C 165.350 383.795 161.600 383.804 160.500 383.755 Z M 63.393 144.667 C 64.758 142.742 67.064 139.442 68.515 137.333 C 74.740 128.295 86.680 116.425 98.616 107.410 C 99.652 106.628 101.520 105.145 102.766 104.116 C 104.089 103.024 108.392 100.380 113.100 97.766 C 121.655 93.015 122.590 92.546 127.833 90.366 C 133.720 87.919 133.858 89.024 126.520 79.833 C 109.941 59.066 92.622 45.052 83.482 45.008 C 74.904 44.967 68.966 64.673 68.970 93.167 C 68.972 106.990 69.234 110.036 71.490 122.492 C 72.643 128.863 72.615 128.972 68.446 134.095 C 66.183 136.875 60.333 147.040 60.333 148.191 C 60.333 148.965 60.389 148.901 63.393 144.667 Z M 201.107 266.316 C 198.870 265.848 189.577 256.518 185.378 250.524 C 183.285 247.535 183.648 244.889 186.343 243.495 C 187.706 242.790 215.781 242.756 217.427 243.457 C 220.288 244.676 221.048 247.623 219.167 250.207 C 217.340 252.716 212.895 257.798 210.163 260.500 C 208.680 261.967 207.096 263.617 206.642 264.167 C 205.025 266.126 203.336 266.782 201.107 266.316 Z M 150.658 226.343 C 141.208 224.373 135.223 220.420 128.938 212.000 C 124.609 206.201 121.385 195.650 121.716 188.367 C 121.856 185.276 121.758 185.426 124.049 184.817 C 134.093 182.147 146.754 183.523 155.333 188.217 C 167.513 194.880 175.048 207.248 175.890 221.957 C 176.141 226.350 176.433 226.097 171.024 226.170 C 168.719 226.201 165.708 226.394 164.333 226.599 C 160.567 227.159 153.979 227.036 150.658 226.343 Z M 239.000 226.323 C 236.708 225.987 234.206 225.796 233.440 225.899 C 230.555 226.283 230.331 226.055 230.348 222.744 C 230.483 196.385 256.341 177.786 283.000 184.872 C 285.039 185.414 285.708 189.422 284.647 194.734 C 282.433 205.817 278.790 212.491 271.404 218.992 C 263.682 225.789 252.553 228.307 239.000 226.323 Z";

export function QioLogo({ size = 18, className }: { size?: number; className?: string }) {
  return (
    <img
      src={qioLogoUrl}
      width={size}
      height={size}
      alt="QioQio"
      draggable={false}
      className={cn("shrink-0 select-none object-contain", className)}
    />
  );
}

export function QioMenuBarSvg({
  size = 16,
  className,
}: {
  size?: number;
  className?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 394 394"
      aria-hidden
      className={cn("shrink-0", className)}
    >
      <path fill="currentColor" fillRule="evenodd" d={MENUBAR_SVG_PATH} />
    </svg>
  );
}

/** Monochrome menu-bar glyph (template image style). */
export function QioGlyph({ state }: { state: "ok" | "paused" | "alert" }) {
  return (
    <span className="relative inline-flex items-center justify-center">
      <QioMenuBarSvg size={16} className={state === "paused" ? "opacity-45" : undefined} />
      {state === "alert" && (
        <span
          aria-hidden
          className="absolute -top-0.5 -right-0.5 size-2 rounded-full bg-amber-500 ring-1 ring-white dark:ring-zinc-900"
        />
      )}
    </span>
  );
}

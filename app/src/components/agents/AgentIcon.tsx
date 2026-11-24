import * as React from "react";
import type { Agent } from "@/data/types";
import { cn } from "@/lib/cn";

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
};

function resolveAgentArt(agent: Pick<Agent, "id" | "name" | "kind">): Art | undefined {
  if (ART[agent.id]) return ART[agent.id];
  const lower = `${agent.id} ${agent.name}`.toLowerCase();
  if (lower.includes("claude")) return ART["claude-code"];
  if (lower.includes("codex")) return ART["codex"];
  if (lower.includes("cursor")) return ART["cursor"];
  if (lower.includes("gemini")) return ART["gemini-cli"];
  if (lower.includes("zed")) return ART["zed"];
  if (lower.includes("windsurf")) return ART["windsurf"];
  if (lower.includes("opencode")) return ART["opencode"];
  if (/\bpi\b/.test(lower) || lower.includes("pi cli")) return ART["pi"];
  if (lower.includes("aider")) return ART["aider"];
  if (lower.includes("crush")) return ART["crush"];
  return undefined;
}

export function AgentIcon({
  agent,
  size = 52,
  className,
}: {
  agent: Pick<Agent, "id" | "name" | "kind">;
  size?: number;
  className?: string;
}) {
  const uid = React.useId().replace(/:/g, "");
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

export function QioLogo({ size = 18 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 32 32" aria-hidden className="shrink-0">
      <defs>
        <linearGradient id="qqlogo" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#3b82f6" />
          <stop offset="1" stopColor="#7c3aed" />
        </linearGradient>
      </defs>
      <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#qqlogo)" />
      <circle cx="14.5" cy="14.5" r="6.5" fill="none" stroke="#fff" strokeWidth="2.6" />
      <path d="M19 19 L24.5 24.5" stroke="#fff" strokeWidth="2.6" strokeLinecap="round" />
      <circle cx="14.5" cy="14.5" r="1.8" fill="#fff" />
    </svg>
  );
}

/** Monochrome menu-bar glyph (template image style). */
export function QioGlyph({ state }: { state: "ok" | "paused" | "alert" }) {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden>
      <circle
        cx="7"
        cy="7"
        r="4.4"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        opacity={state === "paused" ? 0.5 : 1}
      />
      <path
        d="M10.2 10.2 L13.6 13.6"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        opacity={state === "paused" ? 0.5 : 1}
      />
      {state === "ok" && <circle cx="7" cy="7" r="1.3" fill="currentColor" />}
      {state === "alert" && <circle cx="13" cy="3" r="2.4" fill="#ff9f0a" />}
    </svg>
  );
}

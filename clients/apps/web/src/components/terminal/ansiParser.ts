export interface AnsiSpan {
  text: string;
  color?: string;
  bold?: boolean;
  dim?: boolean;
}

const ANSI_FG: Record<number, string> = {
  30: "#5C6370",
  31: "#F47067",
  32: "#57AB5A",
  33: "#E3B341",
  34: "#6CB6FF",
  35: "#DCBDFB",
  36: "#76E3EA",
  37: "#E8ECF2",
  90: "#8B949E",
  91: "#FF938A",
  92: "#8DDB8C",
  93: "#F2CC60",
  94: "#96D0FF",
  95: "#E2C5FF",
  96: "#9CECF2",
  97: "#FFFFFF",
};

// Strips OSC sequences (window title, shell integration) and non-SGR CSI control sequences.
// eslint-disable-next-line no-control-regex
const OSC_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;
// eslint-disable-next-line no-control-regex
const NON_SGR_CSI_RE = /\x1b\[[0-9;?]*[A-LN-Za-ln-z]/g;
// eslint-disable-next-line no-control-regex
const SGR_RE = /\x1b\[([0-9;]*)m/g;

export function parseAnsiSpans(raw: string): AnsiSpan[] {
  const cleaned = raw
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    .replace(OSC_RE, "")
    .replace(NON_SGR_CSI_RE, "");

  const spans: AnsiSpan[] = [];
  let color: string | undefined;
  let bold = false;
  let dim = false;
  let lastIndex = 0;

  SGR_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = SGR_RE.exec(cleaned)) !== null) {
    if (match.index > lastIndex) {
      spans.push({ text: cleaned.slice(lastIndex, match.index), color, bold, dim });
    }
    const params = match[1] ? match[1].split(";").map((n) => Number.parseInt(n, 10)) : [0];
    for (const code of params) {
      if (Number.isNaN(code) || code === 0) {
        color = undefined;
        bold = false;
        dim = false;
      } else if (code === 1) {
        bold = true;
      } else if (code === 2) {
        dim = true;
      } else if (code === 22) {
        bold = false;
        dim = false;
      } else if (code === 39) {
        color = undefined;
      } else if (ANSI_FG[code]) {
        color = ANSI_FG[code];
      }
    }
    lastIndex = SGR_RE.lastIndex;
  }

  if (lastIndex < cleaned.length) {
    spans.push({ text: cleaned.slice(lastIndex), color, bold, dim });
  }
  return spans;
}

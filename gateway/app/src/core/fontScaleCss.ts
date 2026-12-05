export const DEFAULT_FONT_SCALE_NUMBER = 1.04;

const BARE_PX_FONT_SIZE_RE = /(?<![a-zA-Z0-9_-])font-size\s*:\s*([0-9]+(?:\.[0-9]+)?)px\b/g;

/**
 * Rewrites bare pixel `font-size: <N>px` CSS declarations to scale via `--qq-font-scale`,
 * leaving `calc(...)`, `var(...)`, relative units (`em`, `%`), and custom CSS properties untouched.
 */
export function scalePxFontSizesInCss(
  css: string,
  fallbackScale: number = DEFAULT_FONT_SCALE_NUMBER,
): string {
  return css.replace(
    BARE_PX_FONT_SIZE_RE,
    (_match, px: string) => `font-size:calc(${px}px * var(--qq-font-scale, ${fallbackScale}))`,
  );
}

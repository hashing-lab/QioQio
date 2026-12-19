import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";

export type WebThemeMode = "system" | "cream" | "midnight" | "light" | "night";
export type WebLocale = "en-US" | "zh-CN";

const THEME_KEY = "qioqio.web.theme";
const LOCALE_KEY = "qioqio.web.locale";

function readStoredTheme(): WebThemeMode {
  try {
    const raw = window.localStorage.getItem(THEME_KEY);
    if (
      raw === "system" ||
      raw === "cream" ||
      raw === "midnight" ||
      raw === "light" ||
      raw === "night"
    ) {
      return raw;
    }
  } catch {
    // Ignore storage restriction.
  }
  return "system";
}

function readStoredLocale(): WebLocale {
  try {
    const raw = window.localStorage.getItem(LOCALE_KEY);
    if (raw === "zh-CN" || raw === "en-US") return raw;
  } catch {
    // Ignore storage restriction.
  }
  if (typeof navigator !== "undefined" && navigator.language.toLowerCase().startsWith("zh")) {
    return "zh-CN";
  }
  return "en-US";
}

function readSystemDark(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia("(prefers-color-scheme: dark)").matches;
}

export interface UiPrefsValue {
  theme: WebThemeMode;
  setTheme: (next: WebThemeMode) => void;
  resolvedDark: boolean;
  locale: WebLocale;
  setLocale: (next: WebLocale) => void;
  toggleLocale: () => void;
  applyHostDefaults: (hostTheme?: string, hostLocale?: string) => void;
  t: (en: string, zh: string) => string;
}

const DEFAULT_PREFS: UiPrefsValue = {
  theme: "system",
  setTheme: () => {},
  resolvedDark: false,
  locale: "en-US",
  setLocale: () => {},
  toggleLocale: () => {},
  applyHostDefaults: () => {},
  t: (en) => en,
};

const UiPrefsContext = createContext<UiPrefsValue>(DEFAULT_PREFS);

export function UiPrefsProvider({ children }: { children: ReactNode }) {
  const [theme, setThemeState] = useState<WebThemeMode>(readStoredTheme);
  const [locale, setLocaleState] = useState<WebLocale>(readStoredLocale);
  const [systemDark, setSystemDark] = useState<boolean>(readSystemDark);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => setSystemDark(mq.matches);
    mq.addEventListener?.("change", onChange);
    return () => mq.removeEventListener?.("change", onChange);
  }, []);

  const resolvedDark =
    theme === "midnight" || theme === "night" || (theme === "system" && systemDark);

  useEffect(() => {
    if (typeof document === "undefined") return;
    const root = document.documentElement;
    if (theme === "system") {
      delete root.dataset.theme;
    } else {
      root.dataset.theme = theme;
    }
    root.dataset.resolvedDark = resolvedDark ? "true" : "false";
    root.lang = locale;
  }, [locale, resolvedDark, theme]);

  const setTheme = useCallback((next: WebThemeMode) => {
    setThemeState(next);
    try {
      window.localStorage.setItem(THEME_KEY, next);
    } catch {
      // Ignore storage restriction.
    }
  }, []);

  const setLocale = useCallback((next: WebLocale) => {
    setLocaleState(next);
    try {
      window.localStorage.setItem(LOCALE_KEY, next);
    } catch {
      // Ignore storage restriction.
    }
  }, []);

  const toggleLocale = useCallback(() => {
    setLocale(locale === "zh-CN" ? "en-US" : "zh-CN");
  }, [locale, setLocale]);

  const applyHostDefaults = useCallback((hostTheme?: string, hostLocale?: string) => {
    try {
      if (hostTheme && !window.localStorage.getItem(THEME_KEY)) {
        const norm = hostTheme.toLowerCase();
        if (norm === "cream" || norm === "midnight" || norm === "light" || norm === "night" || norm === "system") {
          setThemeState(norm);
        }
      }
      if (hostLocale && !window.localStorage.getItem(LOCALE_KEY)) {
        if (hostLocale === "zh-CN" || hostLocale === "en-US") {
          setLocaleState(hostLocale);
        }
      }
    } catch {
      // Ignore storage restriction.
    }
  }, []);

  const t = useCallback(
    (en: string, zh: string) => (locale === "zh-CN" ? zh : en),
    [locale]
  );

  const value = useMemo<UiPrefsValue>(
    () => ({ theme, setTheme, resolvedDark, locale, setLocale, toggleLocale, applyHostDefaults, t }),
    [applyHostDefaults, locale, resolvedDark, setLocale, setTheme, t, theme, toggleLocale]
  );

  return <UiPrefsContext.Provider value={value}>{children}</UiPrefsContext.Provider>;
}

export function useUiPrefs(): UiPrefsValue {
  return useContext(UiPrefsContext);
}

export const WEB_THEME_OPTIONS: Array<{
  id: WebThemeMode;
  labelEn: string;
  labelZh: string;
  swatch: string;
}> = [
  { id: "system", labelEn: "Follow System", labelZh: "跟随系统", swatch: "linear-gradient(135deg,#FAF7F2 50%,#15181D 50%)" },
  { id: "cream", labelEn: "QioQio Cream", labelZh: "QioQio 暖白", swatch: "#FAF7F2" },
  { id: "midnight", labelEn: "QioQio Midnight", labelZh: "QioQio 午夜", swatch: "#15181D" },
  { id: "light", labelEn: "Classic Light", labelZh: "经典浅色", swatch: "#FFFFFF" },
  { id: "night", labelEn: "Classic Night", labelZh: "经典深色", swatch: "#08090A" },
];

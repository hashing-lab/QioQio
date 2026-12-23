import type { RemoteModelOption } from "@qioqio/protocol";
import { Check, ChevronDown, Cpu, Search, Star, X } from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BubbleDivider, BubbleSectionLabel, FloatingPopover } from "../ui/FloatingMenu";

const FAV_MODELS_KEY = "qioqio.web.fav_models";

function loadFavoriteModels(): string[] {
  try {
    const raw = window.localStorage.getItem(FAV_MODELS_KEY);
    const parsed = raw ? (JSON.parse(raw) as unknown) : [];
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function saveFavoriteModels(ids: string[]): void {
  try {
    window.localStorage.setItem(FAV_MODELS_KEY, JSON.stringify(ids));
  } catch {
    // Ignore storage restriction.
  }
}

export interface ModelPickerPopoverProps {
  models: RemoteModelOption[];
  value: string;
  disabled?: boolean;
  onChange: (modelId: string) => void;
}

export function ModelPickerPopover({
  models,
  value,
  disabled = false,
  onChange,
}: ModelPickerPopoverProps) {
  const { t } = useUiPrefs();
  const [query, setQuery] = useState("");
  const triggerRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const [favorites, setFavorites] = useState<string[]>(loadFavoriteModels);

  const active = models.find((m) => m.id === value);
  const toggleFav = (id: string) => {
    setFavorites((prev) => {
      const next = prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id];
      saveFavoriteModels(next);
      return next;
    });
  };

  const { favItems, grouped } = useMemo(() => {
    const q = query.trim().toLowerCase();
    const filtered = q
      ? models.filter(
          (m) =>
            m.id.toLowerCase().includes(q) ||
            m.label.toLowerCase().includes(q) ||
            (m.provider ?? "").toLowerCase().includes(q)
        )
      : models;
    const favSet = new Set(favorites);
    const favs = filtered.filter((m) => favSet.has(m.id));
    const map = new Map<string, RemoteModelOption[]>();
    for (const m of filtered) {
      const provider = m.provider || "default";
      const list = map.get(provider) ?? [];
      list.push(m);
      map.set(provider, list);
    }
    return { favItems: favs, grouped: Array.from(map.entries()) };
  }, [favorites, models, query]);

  if (models.length === 0) return null;

  return (
    <FloatingPopover
      placement="top"
      align="end"
      fitViewport
      onEscapeInside={() => triggerRef.current?.focus({ preventScroll: true })}
      widthClass="w-[min(290px,calc(100vw_-_2rem))]"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          ref={triggerRef}
          disabled={disabled}
          onClick={toggle}
          aria-label={t("Model", "模型")}
          title={active?.label || undefined}
          aria-expanded={open}
          className={`h-[var(--qio-control-compact-h)] px-1.5 sm:px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 sm:gap-1.5 text-[length:var(--qio-font-xs)] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] disabled:opacity-45 ${
            open
              ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          <Cpu className="w-3.5 h-3.5 shrink-0 opacity-85" />
          <span className="truncate max-w-[48px] min-[360px]:max-w-[76px] sm:max-w-[160px] font-medium">
            {active?.label ?? (value || t("Select Model", "选择模型"))}
          </span>
          <ChevronDown aria-hidden="true" className="hidden min-[360px]:block w-3 h-3 shrink-0 opacity-70" />
        </button>
      )}
    >
      {({ close }) => (
        <div className="space-y-1">
          <div className="px-1.5 pt-1 pb-1">
            <div className="flex items-center gap-1.5 pl-2 pr-1 h-8 rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] focus-within:border-[var(--qio-focus)]">
              <Search className="w-3.5 h-3.5 text-[var(--qio-muted)] shrink-0" />
              <input
                ref={searchRef}
                type="text"
                role="searchbox"
                aria-label={t("Filter models or providers", "搜索模型或提供商")}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("Filter models or providers…", "搜索模型或提供商…")}
                className="min-w-0 flex-1 bg-transparent text-[length:var(--qio-font-xs)] text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none"
              />
              {query ? (
                <button
                  type="button"
                  aria-label={t("Clear model search", "清空模型搜索")}
                  onClick={() => {
                    setQuery("");
                    searchRef.current?.focus();
                  }}
                  className="inline-flex size-6 shrink-0 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                >
                  <X aria-hidden="true" className="size-3.5" />
                </button>
              ) : <span className="size-6 shrink-0" aria-hidden="true" />}
            </div>
          </div>

          <div className="max-h-[min(16rem,max(3rem,calc(50dvh-3rem)))] overflow-y-auto overscroll-y-contain qio-scrollbar space-y-1">
            {favItems.length > 0 && (
              <div>
                <BubbleSectionLabel>{t("Favorites", "常用收藏")}</BubbleSectionLabel>
                {favItems.map((m) => (
                  <ModelRow
                    key={`fav:${m.id}`}
                    model={m}
                    selected={m.id === value}
                    favorite
                    onToggleFav={() => toggleFav(m.id)}
                    onSelect={() => {
                      onChange(m.id);
                      close();
                    }}
                  />
                ))}
                <BubbleDivider />
              </div>
            )}

            {grouped.length === 0 ? (
              <div className="px-3 py-4 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
                {t("No matching models", "无匹配模型")}
              </div>
            ) : (
              grouped.map(([provider, list]) => (
                <div key={provider}>
                  <BubbleSectionLabel>{provider}</BubbleSectionLabel>
                  {list.map((m) => (
                    <ModelRow
                      key={m.id}
                      model={m}
                      selected={m.id === value}
                      favorite={favorites.includes(m.id)}
                      onToggleFav={() => toggleFav(m.id)}
                      onSelect={() => {
                        onChange(m.id);
                        close();
                      }}
                    />
                  ))}
                </div>
              ))
            )}
          </div>
        </div>
      )}
    </FloatingPopover>
  );
}

function ModelRow({
  model,
  selected,
  favorite,
  onToggleFav,
  onSelect,
}: {
  model: RemoteModelOption;
  selected: boolean;
  favorite: boolean;
  onToggleFav: () => void;
  onSelect: () => void;
}) {
  return (
    <div
      className={`w-full rounded-[var(--qio-radius-md)] px-2 py-1.5 flex items-center justify-between gap-1.5 text-[var(--qio-font-xs)] ${
        selected
          ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium"
          : "text-[var(--qio-text)] hover:bg-[var(--qio-hover)]"
      }`}
    >
      <button
        type="button"
        onClick={onSelect}
        className="flex-1 min-w-0 text-left flex items-center gap-1.5 cursor-pointer"
      >
        <span className="truncate" title={model.label}>{model.label}</span>
        {selected && <Check className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />}
      </button>
      <button
        type="button"
        onClick={(e) => {
          e.stopPropagation();
          onToggleFav();
        }}
        aria-label={`Toggle favorite ${model.label}`}
        className={`p-1 rounded hover:bg-black/10 cursor-pointer shrink-0 ${
          favorite ? "text-[var(--qio-warning)]" : "text-[var(--qio-muted)] opacity-60 hover:opacity-100"
        }`}
      >
        <Star className={`w-3 h-3 ${favorite ? "fill-current" : ""}`} />
      </button>
    </div>
  );
}

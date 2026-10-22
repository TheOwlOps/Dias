import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";

export type Locale = "vi" | "en" | "zh" | "ja" | "ko" | "es" | "fr" | "de";

const LS_KEY = "boom.locale";
const DEFAULT_LOCALE: Locale = "vi";

type Dict = Record<string, unknown>;

/** Values for `{name}` placeholders in a translated string. */
export type TranslateParams = Record<string, string | number>;

/**
 * Substitute `{name}` placeholders in `template` from `params`, in a single
 * pass: replacement values are never re-scanned, so a value that itself
 * contains `{count}` stays literal. A placeholder with no matching param is
 * kept verbatim (`{name}`), so a missing param is visible in QA instead of
 * silently blank. Params the template does not use are ignored. Without
 * params the template is returned untouched.
 *
 * Convention: for any given key, a call site uses ONE substitution
 * mechanism — either `t(key, params)` or a manual `.replace()` on the result
 * of `t(key)` — never both for the same placeholder.
 */
export function interpolate(template: string, params?: TranslateParams): string {
  if (!params) return template;
  return template.replace(/\{([A-Za-z0-9_]+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

interface LanguageContextValue {
  locale: Locale;
  setLocale: (l: Locale) => void;
  /**
   * Translate a dot-separated key, e.g. t("settings.title"). Falls back to
   * the key. With `params`, `{name}` placeholders in the string are filled
   * from it (see `interpolate`); without, the raw string is returned as-is.
   */
  t: (key: string, params?: TranslateParams) => string;
}

const LanguageContext = createContext<LanguageContextValue>({
  locale: DEFAULT_LOCALE,
  setLocale: () => {},
  t: (k) => k,
});

function get(obj: Dict, path: string): unknown {
  return path.split(".").reduce<unknown>((acc, part) => {
    if (acc && typeof acc === "object" && part in (acc as Dict)) {
      return (acc as Dict)[part];
    }
    return undefined;
  }, obj);
}

export function LanguageProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => {
    try {
      const saved = localStorage.getItem(LS_KEY);
      if (saved && LOCALES.some((l) => l.id === saved)) return saved as Locale;
    } catch {
      // ignore
    }
    return DEFAULT_LOCALE;
  });
  const [dict, setDict] = useState<Dict>({});

  useEffect(() => {
    let cancelled = false;
    fetch(`/locales/${locale}.json`)
      .then((r) => (r.ok ? r.json() : Promise.reject()))
      .then((d: Dict) => {
        if (!cancelled) setDict(d);
      })
      .catch(() => {
        if (!cancelled) setDict({});
      });
    return () => {
      cancelled = true;
    };
  }, [locale]);

  const setLocale = useCallback((l: Locale) => {
    setLocaleState(l);
    try {
      localStorage.setItem(LS_KEY, l);
    } catch {
      // ignore
    }
  }, []);

  const t = useCallback(
    (key: string, params?: TranslateParams): string => {
      const v = get(dict, key);
      return interpolate(typeof v === "string" ? v : key, params);
    },
    [dict],
  );

  return (
    <LanguageContext.Provider value={{ locale, setLocale, t }}>
      {children}
    </LanguageContext.Provider>
  );
}

export function useLanguage(): LanguageContextValue {
  return useContext(LanguageContext);
}

export const LOCALES: Array<{ id: Locale; label: string; native: string }> = [
  { id: "vi", label: "Vietnamese", native: "Tiếng Việt" },
  { id: "en", label: "English", native: "English" },
  { id: "zh", label: "Chinese", native: "中文" },
  { id: "ja", label: "Japanese", native: "日本語" },
  { id: "ko", label: "Korean", native: "한국어" },
  { id: "es", label: "Spanish", native: "Español" },
  { id: "fr", label: "French", native: "Français" },
  { id: "de", label: "German", native: "Deutsch" },
];

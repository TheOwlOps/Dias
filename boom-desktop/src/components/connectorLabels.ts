/**
 * connectorLabels — friendly labels for connectors.
 *
 * The backend uses technical ids (gmail, meta_ads, ...) and tool names
 * (gmail_send, canva_create). This module maps them to human-readable
 * labels so users instantly understand what each service does.
 *
 * The strings themselves live in the locale tree under
 * `connectors.items.<id>.{label,description}` (plus
 * `connectors.fallbackDescription` for unknown ids) so every locale
 * gets its own wording — callers pass their `t` from useLanguage(),
 * the same way every other label helper in this codebase consumes it.
 */
import type { TranslateParams } from "../lib/language";

/** One connector's display info. */
export interface ConnectorLabel {
  /** Display name, e.g. "Gmail". */
  label: string;
  /** Short localized description, e.g. "Read, search and send email". */
  description: string;
}

type Translate = (key: string, params?: TranslateParams) => string;

/** Connector ids with localized labels. Covers all 22 backend connectors. */
export const CONNECTOR_IDS: readonly string[] = [
  "gmail",
  "email",
  "gcalendar",
  "gdrive",
  "github",
  "spotify",
  "social",
  "places",
  "flightaware",
  "duffel",
  "ticketmaster",
  "health",
  "gsearchconsole",
  "ganalytics",
  "gads",
  "canva",
  "finances",
  "meta_ads",
  "shopify",
  "stripe",
  "tailscale",
  "qbooks",
];

/** Display label for a connector id, resolved through `t`. */
export function connectorLabel(id: string, t: Translate): ConnectorLabel {
  const key = id.toLowerCase();
  if (CONNECTOR_IDS.includes(key)) {
    return {
      label: t(`connectors.items.${key}.label`),
      description: t(`connectors.items.${key}.description`),
    };
  }
  // Fallback for unknown connector ids — prettify the id.
  const label = id
    .split(/[_-]/)
    .map((w) => (w.length > 0 ? w[0].toUpperCase() + w.slice(1) : w))
    .join(" ");
  return { label, description: t("connectors.fallbackDescription") };
}
